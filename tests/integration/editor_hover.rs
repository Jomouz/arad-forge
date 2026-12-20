// SPDX-License-Identifier: GPL-3.0-only
//! Real pointer hit testing, including the transition under a sticky canvas card.

use std::time::{Duration, Instant};

use arad_forge::{
    core::{
        archive::{Source, classic::ClassicPack, crypto::CLASSIC_XOR_KEY},
        text::TextEncoding,
    },
    service::UserPrefs,
    ui::{AradForgeApp, EditorPalette},
};
use cpui::{Color, Context, Key, Offscreen, accesskit::Rect};

use crate::fixtures::{build_synthetic_npk, build_synthetic_v2_img};

const TAG_DWELL_MS: u64 = 350;
const MEDIA_DWELL_MS: u64 = 200;

struct Editor {
    app: AradForgeApp,
    ctx: Context,
    target: Offscreen,
    canvas: Rect,
    palette: EditorPalette,
    now: Instant,
}

impl Editor {
    fn new() -> Self {
        let path = "sample/idle.act";
        let script = b"[basic motion]\n\t`Animation/stay.ani`\n";
        let ani = b"[LOOP] 1\n[FRAME000]\n[IMAGE] `sample/idle.img` 0\n[DELAY] 100\n\
                    [FRAME001]\n[IMAGE] `sample/idle.img` 1\n[DELAY] 100\n";
        let source = Source::Classic(ClassicPack::from_memory_files(
            b"Script/".to_vec(),
            1,
            CLASSIC_XOR_KEY,
            TextEncoding::UTF8,
            &[(path, script), ("sample/animation/stay.ani", ani)],
        ));
        Self::with_source(source, path)
    }

    fn with_source(source: Source, path: &str) -> Self {
        let mut app = AradForgeApp::with_prefs(UserPrefs::default());
        app.load_source_sync(source);
        app.set_layout_preset(false, false);
        app.select_file(path);
        let mut ctx = Context::new(app.current_cpui_theme());
        let mut target = Offscreen::new(960.0, 620.0, 1.0).unwrap();
        let now = Instant::now();
        for _ in 0..2 {
            ctx.input.time = Some(now);
            ctx.frame(&mut target, &mut app);
        }
        let canvas = ctx
            .accessibility()
            .nodes
            .iter()
            .find(|(_, node)| node.label() == Some("文件编辑器"))
            .and_then(|(_, node)| node.bounds())
            .expect("editor canvas");
        let palette = app.current_editor_palette(ctx.theme());
        Self {
            app,
            ctx,
            target,
            canvas,
            palette,
            now,
        }
    }

    fn hover(&mut self, point: (f32, f32), dwell_ms: u64) {
        // Deliver the move, then a stationary frame past the hover delay. Never leave the canvas.
        self.ctx.input.pointer = Some(point);
        for delta in [16, dwell_ms] {
            self.now += Duration::from_millis(delta);
            self.ctx.input.time = Some(self.now);
            self.ctx.frame(&mut self.target, &mut self.app);
        }
    }

    fn control(&self, label: &str) -> Option<Rect> {
        self.ctx.accessibility().nodes.iter().find_map(|(_, node)| {
            (node.label() == Some(label) || node.value() == Some(label))
                .then(|| node.bounds())
                .flatten()
        })
    }

    fn rows(&self) -> impl Iterator<Item = &[u32]> {
        let shot = self.target.snapshot();
        let rect = self.canvas;
        shot.pixels
            .chunks_exact(shot.width as usize)
            .take(rect.y1 as usize)
            .skip(rect.y0 as usize)
            .map(move |row| &row[rect.x0 as usize..rect.x1 as usize])
    }

    // Locate actual ink before the card can obscure the next row. Allow for font antialiasing.
    fn ink(&self, color: Color, after_x: f32) -> (f32, f32) {
        self.ink_between(color, after_x, f32::INFINITY)
    }

    fn ink_between(&self, color: Color, after_x: f32, before_x: f32) -> (f32, f32) {
        let [r, g, b] = [color.r, color.g, color.b].map(|c| (c * 255.0).round() as u8);
        let mut points = Vec::new();
        for (y, row) in self.rows().enumerate() {
            for (x, pixel) in row.iter().enumerate() {
                let [_, pr, pg, pb] = pixel.to_be_bytes();
                if pr.abs_diff(r).max(pg.abs_diff(g)).max(pb.abs_diff(b)) <= 20 {
                    let x = self.canvas.x0 as usize + x;
                    if x > after_x as usize && x < before_x as usize {
                        points.push((x, self.canvas.y0 as usize + y));
                    }
                }
            }
        }
        assert!(!points.is_empty(), "missing editor text in {color:?}");
        points.sort_unstable();
        let (x, y) = points[points.len() / 2];
        (x as f32 + 0.5, y as f32 + 0.5)
    }

    fn tag_card_visible(&self) -> bool {
        // Canvas text has no accessibility nodes. Only the card's accent strip spans this many
        // consecutive rows, unlike a caret, glyph, or hover underline.
        let c = self.palette.accent;
        let accent = u32::from_be_bytes([1.0, c.r, c.g, c.b].map(|v| (v * 255.0).round() as u8));
        let mut runs = vec![0; self.target.snapshot().width as usize];
        for row in self.rows() {
            for (run, pixel) in runs.iter_mut().zip(row) {
                *run = if *pixel == accent { *run + 1 } else { 0 };
                if *run >= 40 {
                    return true;
                }
            }
        }
        false
    }
}

#[test]
fn editor_pointer_moves_inside_the_same_canvas_request_frames() {
    let mut editor = Editor::new();
    let x = editor.canvas.x0 as f32 + 100.0;
    let y = editor.canvas.y0 as f32 + 20.0;
    editor.hover((x, y), 16);
    editor.ctx.input.pointer = Some((x + 5.0, y));
    assert!(!editor.ctx.hover_changed());
    assert!(editor.ctx.pointer_moved());
}

#[test]
fn a_numeric_operand_uses_real_pointer_hover_and_ctrl_click() {
    let mut editor = Editor::with_source(super::appearance::fixture(), "equipment/part.equ");
    let point = editor.ink(editor.palette.tok_number, 0.0);
    editor.hover(point, MEDIA_DWELL_MS);
    let until = Instant::now() + Duration::from_secs(5);
    while editor.control("102 · Member").is_none() {
        assert!(Instant::now() < until, "missing set member at {point:?}");
        std::thread::sleep(Duration::from_millis(10));
        editor.hover(point, 16);
    }
    editor.ctx.input.command = true;
    editor.ctx.input.pressed = true;
    editor.ctx.input.released = true;
    editor.hover(point, 16);
    assert_eq!(
        editor.app.session.selected_path.as_deref(),
        Some("equipment/main.equ")
    );
}

#[test]
fn map_hover_and_ctrl_click_use_the_id_not_the_coordinate() {
    let path = "map/test.map";
    let source = Source::Classic(ClassicPack::from_memory_files(
        b"demo".to_vec(),
        1,
        CLASSIC_XOR_KEY,
        TextEncoding::UTF8,
        &[
            (
                path,
                b"[passive object]\n1234\n    1234 0 0\n[/passive object]",
            ),
            ("passiveobject/passiveobject.lst", b"1234 `prop.obj`"),
            ("passiveobject/prop.obj", b"[name] `Prop`"),
        ],
    ));
    let mut editor = Editor::with_source(source, path);
    let color = editor.palette.tok_number;
    let coord = editor.ink(color, 0.0);
    let id = editor.ink_between(color, 0.0, coord.0 - 20.);
    editor.hover(coord, MEDIA_DWELL_MS);
    assert!(editor.control("被动对象").is_none());
    let until = Instant::now() + Duration::from_secs(5);
    while editor.control("1234 · Prop").is_none() {
        editor.hover(id, MEDIA_DWELL_MS);
        assert!(Instant::now() < until, "missing prop at {id:?}");
        std::thread::sleep(Duration::from_millis(10));
    }
    editor.ctx.input.command = true;
    editor.ctx.input.pressed = true;
    editor.ctx.input.released = true;
    editor.hover(id, 16);
    assert_eq!(
        editor.app.session.selected_path.as_deref(),
        Some("passiveobject/prop.obj")
    );
}

#[test]
fn inline_annotation_does_not_open_tag_card() {
    let mut editor = Editor::new();
    let tag = editor.ink(editor.palette.tok_tag, 0.0);
    let hint = editor.ink(editor.palette.inlay_fg, tag.0);
    editor.hover(hint, TAG_DWELL_MS);
    assert!(
        !editor.tag_card_visible(),
        "tag card over inline annotation"
    );
}

#[test]
fn blank_space_after_annotation_does_not_open_tag_card() {
    let mut editor = Editor::new();
    let tag = editor.ink(editor.palette.tok_tag, 0.0);
    editor.hover((editor.canvas.x1 as f32 - 80.0, tag.1), TAG_DWELL_MS);
    assert!(!editor.tag_card_visible(), "tag card over trailing space");
}

#[test]
fn returning_to_the_tag_during_gap_transit_keeps_its_card() {
    let mut editor = Editor::new();
    let tag = editor.ink(editor.palette.tok_tag, 0.0);
    let path = editor.ink(editor.palette.tok_str, 0.0);
    editor.hover(tag, TAG_DWELL_MS);
    assert!(editor.tag_card_visible());
    editor.hover(path, 16);
    assert!(
        editor.tag_card_visible(),
        "in transit over another candidate"
    );
    editor.hover(tag, 16);
    assert!(
        editor.tag_card_visible(),
        "returning must not restart dwell"
    );
    editor.hover(tag, MEDIA_DWELL_MS);
    assert!(
        editor.tag_card_visible(),
        "discard the interrupted candidate"
    );
}

#[test]
fn escape_closes_tag_card_until_the_pointer_moves_and_settings_are_respected() {
    let mut editor = Editor::new();
    let tag = editor.ink(editor.palette.tok_tag, 0.0);
    editor.hover(tag, 180);
    assert!(
        !editor.tag_card_visible(),
        "brief pass should not trigger a card"
    );
    editor.hover(tag, TAG_DWELL_MS);
    assert!(editor.tag_card_visible());
    editor.ctx.input.keys.push(Key::Escape);
    editor.hover(tag, TAG_DWELL_MS);
    assert!(
        !editor.tag_card_visible(),
        "Escape must not immediately re-arm the card"
    );
    editor.hover((tag.0 + 12.0, tag.1), TAG_DWELL_MS);
    assert!(editor.tag_card_visible());
    editor.app.editor.show_hover_cards = false;
    editor.hover(tag, TAG_DWELL_MS);
    assert!(
        !editor.tag_card_visible(),
        "disabled cards must not paint or intercept clicks"
    );
}

fn check_animation_preview(hover_tag_first: bool) {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("sprite_sample.npk"),
        build_synthetic_npk(&[("sprite/sample/idle.img", &build_synthetic_v2_img())]),
    )
    .unwrap();
    let mut editor = Editor::new();
    editor.app.session.mount_image_packs(dir.path()).unwrap();
    let path = editor.ink(editor.palette.tok_str, 0.0);
    if !hover_tag_first {
        editor.app.editor.show_hover_cards = false;
        editor.ctx.input.pressed = true;
        editor.ctx.input.released = true;
        editor.hover((path.0 - 12.0, path.1), 16);
    }
    if hover_tag_first {
        let tag = editor.ink(editor.palette.tok_tag, 0.0);
        assert!(!editor.tag_card_visible(), "unexpected card before hover");
        editor.hover(tag, TAG_DWELL_MS);
        assert!(editor.tag_card_visible(), "missing [basic motion] card");
    }
    editor.hover(path, MEDIA_DWELL_MS);
    assert!(
        !editor.tag_card_visible(),
        "tag card over the animation path"
    );
    for label in ["stay.ani", "ANI 1/2"] {
        assert!(
            editor.control(label).is_some(),
            "missing animation preview: {label}"
        );
    }
    assert!(
        editor.rows().any(|row| row.contains(&0xffff_0000)),
        "missing red pixels from the decoded animation frame"
    );
    let button = editor.control("打开 .ani").expect("animation action");
    let point = (
        ((button.x0 + button.x1) * 0.5) as f32,
        ((button.y0 + button.y1) * 0.5) as f32,
    );
    editor.hover(point, 16);
    assert!(
        editor.control("打开 .ani").is_some(),
        "media card should own its buttons"
    );
    if hover_tag_first {
        editor.ctx.input.keys.push(Key::Escape);
    } else {
        editor.ctx.input.text = "X".into();
    }
    editor.hover(point, MEDIA_DWELL_MS);
    if !hover_tag_first {
        assert!(editor.app.editor.text().contains('X'));
    }
    assert!(
        editor.control("打开 .ani").is_none(),
        "stale preview after edit or Escape"
    );
}

#[test]
fn media_works_without_tag_cards_and_closes_on_edit() {
    check_animation_preview(false);
}

#[test]
fn moving_directly_from_tag_to_next_line_previews_animation() {
    check_animation_preview(true);
}

#[test]
fn quest_number_hover_and_jump_resolve_the_correct_registry() {
    use arad_forge::core::script::buffer::Pos;
    for (script, label, target) in [
        (
            "[monster reward item]\n54321 -1 -1 77 1 50 2\n[/monster reward item]",
            "54321 · Guard",
            "monster/guard.mob",
        ),
        (
            "[type] `[seeking]`\n[int data]\n54321 3\n[/int data]",
            "54321 · Token",
            "stackable/token.stk",
        ),
    ] {
        let path = "n_quest/sample.qst";
        let source = Source::Classic(ClassicPack::from_memory_files(
            b"Script/".to_vec(),
            1,
            CLASSIC_XOR_KEY,
            TextEncoding::UTF8,
            &[
                (path, script.as_bytes()),
                ("monster/monster.lst", b"54321 `guard.mob`"),
                ("monster/guard.mob", b"[name] `Guard`"),
                ("stackable/stackable.lst", b"54321 `token.stk`"),
                ("stackable/token.stk", b"[name] `Token`"),
            ],
        ));
        let mut editor = Editor::with_source(source, path);
        let point =
            editor.ink_between(editor.palette.tok_number, 0., editor.canvas.x0 as f32 + 90.);
        let until = Instant::now() + Duration::from_secs(5);
        while editor.control(label).is_none() {
            editor.hover(point, MEDIA_DWELL_MS);
            assert!(Instant::now() < until, "missing {label}");
            std::thread::yield_now();
        }
        assert!(editor.control("脚本").is_some());
        editor.ctx.input.push_key(Key::Escape);
        editor.hover(point, 16);
        editor.ctx.input.pressed = true;
        editor.ctx.input.released = true;
        editor.hover(point, 16);
        let line = script
            .lines()
            .position(|line| line.contains("54321"))
            .unwrap();
        let pos = Pos::new(line, 2);
        editor.app.editor.select_range(pos, pos);
        editor.ctx.input.push_key(Key::F12);
        editor.hover(point, 16);
        assert_eq!(editor.app.session.selected_path.as_deref(), Some(target));
    }
}

#[test]
fn ctrl_hover_tracks_modifier_without_pointer_motion() {
    let mut editor = Editor::new();
    let tag = editor.ink(editor.palette.tok_tag, 0.0);
    editor.app.editor.hover_requires_ctrl = true;
    for held in [false, true, false, true] {
        editor.ctx.input.command = held;
        editor.hover(tag, TAG_DWELL_MS);
        assert_eq!(editor.tag_card_visible(), held);
    }
}

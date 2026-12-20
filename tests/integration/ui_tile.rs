// SPDX-License-Identifier: GPL-3.0-only
use super::ui_cash_shop::{click, screenshot};
use arad_forge::{
    core::{
        archive::{Source, classic::ClassicPack, crypto::CLASSIC_XOR_KEY},
        text::{EncodingChoice, TextEncoding},
    },
    service::UserPrefs,
    ui::AradForgeApp,
};
use cpui::{Context, Offscreen};

fn shown(ctx: &Context, label: &str) -> bool {
    ctx.accessibility()
        .nodes
        .iter()
        .any(|(_, n)| n.label() == Some(label) || n.value() == Some(label))
}

fn contains(ctx: &Context, text: &str) -> bool {
    ctx.accessibility().nodes.iter().any(|(_, n)| {
        [n.label(), n.value()]
            .into_iter()
            .flatten()
            .any(|s| s.contains(text))
    })
}

fn draw(ctx: &mut Context, target: &mut Offscreen, app: &mut AradForgeApp) {
    draw_until_ready(ctx, target, app, std::time::Duration::from_secs(3));
}

fn draw_until_ready(
    ctx: &mut Context,
    target: &mut Offscreen,
    app: &mut AradForgeApp,
    timeout: std::time::Duration,
) {
    ctx.input.pointer = None;
    let deadline = std::time::Instant::now() + timeout;
    loop {
        ctx.frame(target, app);
        if shown(ctx, "图块定位")
            && !contains(ctx, "正在读取对象")
            && !contains(ctx, "正在读取背景")
        {
            // Allow the editor to reflow after the preview changes its height.
            for _ in 0..3 {
                ctx.frame(target, app);
            }
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "tile preview not ready"
        );
        std::thread::sleep(std::time::Duration::from_millis(15));
    }
}

#[test]
fn tile_click_selects_source_and_switches_layers() {
    let source = Source::Classic(ClassicPack::from_memory_files(
        b"Script/".to_vec(),
        1,
        CLASSIC_XOR_KEY,
        TextEncoding::UTF8,
        &[
            (
                "map/a.map",
                b"[tile]\n`a.til` `a.til` `a.til`\n[/tile]\n[extended tile]\n\
                `1.til` `2.til` `3.til`\n`4.til` `5.til` `6.til`\n\
                `7.til` `8.til` `9.til` `tail.til`\n[/extended tile]",
            ),
            ("event/map/a.bm", b"[tile]\n1 1 12 -3 2 1\n[/tile]"),
        ],
    ));
    let mut app = AradForgeApp::with_prefs(UserPrefs::default());
    app.load_source_sync(source);
    app.select_file("map/a.map");
    let mut ctx = Context::new(app.current_cpui_theme());
    let mut target = Offscreen::new(1080., 760., 1.).unwrap();
    draw(&mut ctx, &mut target, &mut app);
    let bounds = ctx
        .accessibility()
        .nodes
        .iter()
        .find_map(|(_, node)| {
            (node.label() == Some("图块定位"))
                .then(|| node.bounds())
                .flatten()
        })
        .unwrap();
    let point = |cell: f64| {
        Some((
            (bounds.x0 + bounds.width() * cell / 3.0) as f32,
            (bounds.y0 + bounds.height() * 0.5) as f32,
        ))
    };
    ctx.input.pointer = point(0.5);
    ctx.frame(&mut target, &mut app);
    assert!(contains(&ctx, "第 基1 格"));
    ctx.input.pointer = point(1.5);
    assert!(!ctx.hover_changed());
    assert!(ctx.pointer_moved());
    ctx.frame(&mut target, &mut app);
    assert!(contains(&ctx, "第 基2 格"));
    if let Some(out) = std::env::var_os("ARAD_FORGE_UI_REVIEW_OUTPUT") {
        let out = std::path::PathBuf::from(out);
        std::fs::create_dir_all(&out).unwrap();
        screenshot(&mut target, out.join("map-tile-hover.png"));
    }
    click(&mut ctx, &mut target, &mut app, "图块定位");
    assert_eq!(
        app.editor.cursor_snapshot().selected_text.as_deref(),
        Some("`a.til`")
    );
    click(&mut ctx, &mut target, &mut app, "扩展");
    draw(&mut ctx, &mut target, &mut app);
    assert!(shown(
        &ctx,
        "3 列 × 3 行 · 末行不足，忽略 1 格 · 未挂载 NPK · 9 格缺资源"
    ));
    click(&mut ctx, &mut target, &mut app, "图块定位");
    assert_eq!(
        app.editor.cursor_snapshot().selected_text.as_deref(),
        Some("`5.til`")
    );
    app.select_file("event/map/a.bm");
    draw(&mut ctx, &mut target, &mut app);
    assert!(shown(&ctx, "3 格 · 顺序示意 · 3 格缺资源"));
    assert!(!shown(&ctx, "灰色背景"));
    click(&mut ctx, &mut target, &mut app, "棋盘路线");
    ctx.frame(&mut target, &mut app);
    assert!(!shown(&ctx, "图块定位"));
    click(&mut ctx, &mut target, &mut app, "棋盘路线");
    draw(&mut ctx, &mut target, &mut app);
    app.editor.set_text("[type] `none`".into(), false);
    ctx.frame(&mut target, &mut app);
    assert!(!shown(&ctx, "图块定位"));
}

#[test]
fn indexed_extension_draws_large_grid_and_selects_its_number() {
    let room = format!(
        "[tile] {}\n[extended tile]\n[extended fullview]\n[tile files] 7 `a.til`\n[/tile files]\n\
         [tile map]\n14 {}\n[/tile map]\n[/extended tile]\n[map name] \x60Harbor lookout\x60",
        "`a.til` ".repeat(15),
        "7 ".repeat(299)
    );
    let source = Source::Classic(ClassicPack::from_memory_files(
        b"demo".to_vec(),
        1,
        CLASSIC_XOR_KEY,
        TextEncoding::UTF8,
        &[
            ("map/a.map", room.as_bytes()),
            ("map/a.til", b"[image] `` 0"),
        ],
    ));
    let mut app = AradForgeApp::with_prefs(UserPrefs::default());
    app.load_source_sync(source);
    app.select_file("map/a.map");
    let mut ctx = Context::new(app.current_cpui_theme());
    let mut target = Offscreen::new(1080., 760., 1.).unwrap();
    draw(&mut ctx, &mut target, &mut app);
    assert!(contains(&ctx, "15 列 · 基础 + 20 行"));
    assert!(shown(&ctx, "Harbor lookout"));
    assert!(contains(&ctx, "1 格缺资源"));
    click(&mut ctx, &mut target, &mut app, "扩展");
    draw(&mut ctx, &mut target, &mut app);
    assert!(contains(&ctx, "15 列 × 20 行"));
    click(&mut ctx, &mut target, &mut app, "图块定位");
    assert_eq!(
        app.editor.cursor_snapshot().selected_text.as_deref(),
        Some("7")
    );
}

#[test]
fn map_matte_stays_inside_the_canvas_and_follows_layer_switches() {
    let mut app = AradForgeApp::with_prefs(UserPrefs::default());
    app.load_source_sync(Source::Classic(ClassicPack::from_memory_files(
        b"demo".to_vec(),
        1,
        CLASSIC_XOR_KEY,
        TextEncoding::UTF8,
        &[
            ("map/a.map", b"[tile] `a.til`\n[extended tile] `a.til`"),
            ("map/a.til", b"[image] `` 0"),
        ],
    )));
    app.select_file("map/a.map");
    let mut ctx = Context::new(app.current_cpui_theme());
    let mut target = Offscreen::new(1080., 760., 1.).unwrap();
    for (action, gray) in [
        (None, true),
        (Some("灰色背景"), false),
        (Some("扩展"), false),
        (Some("灰色背景"), true),
        (Some("基础"), true),
    ] {
        if let Some(label) = action {
            click(&mut ctx, &mut target, &mut app, label);
        }
        draw(&mut ctx, &mut target, &mut app);
        let bounds = ctx
            .accessibility()
            .nodes
            .iter()
            .find(|(_, n)| n.label() == Some("图块定位"))
            .unwrap()
            .1
            .bounds()
            .unwrap();
        let shot = target.snapshot();
        let row = (bounds.y0 + 10.) as usize * shot.width as usize;
        let edge = row + bounds.x0 as usize;
        let outside = shot.pixels[edge - 5] & 0xffffff;
        assert_ne!(outside, 0x767676);
        assert_eq!(
            shot.pixels[edge + 5] & 0xffffff,
            if gray { 0x767676 } else { outside }
        );
    }
}

#[test]
fn stock_board_without_registered_endpoints_uses_script_order() {
    let coords = format!(
        "[tile pos]\n212 135\n{}241 500\n[/tile pos]",
        "100 100\n".repeat(30)
    );
    let board = format!("[tile]\n{}[/tile]", "42 0\n".repeat(32));
    let mut app = AradForgeApp::with_prefs(UserPrefs::default());
    app.load_source_sync(Source::Classic(ClassicPack::from_memory_files(
        b"Script/".to_vec(),
        1,
        CLASSIC_XOR_KEY,
        TextEncoding::UTF8,
        &[
            ("event/map/a.bm", board.as_bytes()),
            ("event/bluemarble.blu", coords.as_bytes()),
        ],
    )));
    app.select_file("event/map/a.bm");
    let mut ctx = Context::new(app.current_cpui_theme());
    let mut target = Offscreen::new(1080., 760., 1.).unwrap();
    draw(&mut ctx, &mut target, &mut app);
    assert!(shown(&ctx, "32 格 · 顺序示意 · 32 格缺资源"));
}

#[test]
fn tile_remount_and_live_edits_preserve_bounds_and_exact_frames() {
    use crate::fixtures::{build_synthetic_npk, build_synthetic_v2_img};
    let root = tempfile::tempdir().unwrap();
    let mut app = AradForgeApp::with_prefs(UserPrefs::default());
    app.load_source_sync(Source::Classic(ClassicPack::from_memory_files(
        b"Script/".to_vec(),
        1,
        CLASSIC_XOR_KEY,
        TextEncoding::UTF8,
        &[
            ("map/a.map", b"[tile]\n`a.til`\n[/tile]"),
            ("map/a.til", b"[image] `map/a.img` 0\n[img pos] 10"),
            ("map/b.til", b"[image] `map/a.img` 99"),
        ],
    )));
    app.select_file("map/a.map");
    let mut ctx = Context::new(app.current_cpui_theme());
    let mut target = Offscreen::new(1080., 760., 1.).unwrap();
    for (x, expected) in [(-12i32, "236 × 488 px"), (230, "234 × 488 px")] {
        let dir = root.path().join(x.to_string()).join("ImagePacks2");
        std::fs::create_dir_all(&dir).unwrap();
        let mut img = build_synthetic_v2_img();
        // First V2 frame: 32-byte header, key_x at byte 20 of the record.
        img[52..56].copy_from_slice(&x.to_le_bytes());
        std::fs::write(
            dir.join("sprite_map.npk"),
            build_synthetic_npk(&[("sprite/map/a.img", &img)]),
        )
        .unwrap();
        app.session.mount_image_packs(&dir).unwrap();
        draw(&mut ctx, &mut target, &mut app);
        assert!(shown(&ctx, "图层贴图"));
        assert!(shown(&ctx, expected), "expected {expected}");
    }
    app.editor
        .set_text("// shift\n[tile]\n   `a.til`\n[/tile]".into(), false);
    draw(&mut ctx, &mut target, &mut app);
    click(&mut ctx, &mut target, &mut app, "图块定位");
    assert_eq!(
        app.editor.cursor_snapshot().selected_text.as_deref(),
        Some("`a.til`")
    );
    assert_eq!(app.editor.caret().line, 2);
    app.editor.set_text("[tile] `b.til`".into(), false);
    draw(&mut ctx, &mut target, &mut app);
    assert!(!shown(&ctx, "图层贴图"));
    assert!(contains(&ctx, "1 格缺资源"));
}

#[test]
fn actor_layers_follow_live_placements_and_click_the_frontmost_id() {
    use crate::fixtures::{build_synthetic_npk, build_synthetic_v2_img_with_size};
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("ImagePacks2");
    std::fs::create_dir(&dir).unwrap();
    let img = build_synthetic_v2_img_with_size(40, 40);
    std::fs::write(
        dir.join("sprite_map.npk"),
        build_synthetic_npk(&[("sprite/map/pose.img", &img)]),
    )
    .unwrap();
    // Both sprites project to the center. The monster is further forward in
    // world Y, even though it occurs first in the script and has non-zero Z.
    let room = "[tile] `a.til`\n[monster condition]\n007 1 0 112 160 40 1 1\n`[fixed]` `[normal]`\n[/monster condition]\n[special passive object]\n7 112 120 0 1 `[trap]` 9 1 2 3 4\n[/special passive object]";
    let mut app = AradForgeApp::with_prefs(UserPrefs::default());
    app.load_source_sync(Source::Classic(ClassicPack::from_memory_files(
        b"demo".to_vec(), 1, CLASSIC_XOR_KEY, TextEncoding::UTF8,
        &[
            ("map/room.map", room.as_bytes()),
            ("map/a.til", b"[image] `` 0"),
            ("passiveobject/passiveobject.lst", b"7 `box.obj`"),
            ("passiveobject/box.obj", b"[name] `Box`\n[basic motion] `box.ani`"),
            ("passiveobject/box.ani", b"[FRAME000]\n[IMAGE] `map/pose.img` 1\n[IMAGE POS] -22 -22"),
            ("monster/monster.jpn.lst", b"7 `guard.mob`"),
            ("monster/guard.mob", b"[name] `Guard`\n[waiting action] `act/stay.act`"),
            ("monster/act/stay.act", b"[motion]\n[base ani] `../stay.ani`\n[/motion]"),
            ("monster/stay.ani", b"[FRAME000]\n[IMAGE] `map/pose.img` 99\n[FRAME001]\n[IMAGE] `map/pose.img` 0\n[IMAGE POS] -22 -22"),
        ],
    )));
    app.select_file("map/room.map");
    let mut ctx = Context::new(app.current_cpui_theme());
    let mut target = Offscreen::new(1080., 760., 1.).unwrap();
    draw(&mut ctx, &mut target, &mut app);
    assert!(contains(&ctx, "2 个仅标点"));
    app.session.mount_image_packs(&dir).unwrap();
    draw(&mut ctx, &mut target, &mut app);
    assert!(shown(&ctx, "被动对象贴图") && shown(&ctx, "怪物贴图"));
    click(&mut ctx, &mut target, &mut app, "图块定位");
    assert_eq!(
        app.editor.cursor_snapshot().selected_text.as_deref(),
        Some("007")
    );
    assert!(contains(&ctx, "条件怪物 #7 Guard"));
    // A missing object is marked above the monster, even at a smaller world Y.
    app.editor
        .set_text(room.replace("7 112 120", "8 112 120"), false);
    draw(&mut ctx, &mut target, &mut app);
    assert!(shown(&ctx, "怪物贴图") && contains(&ctx, "1 个仅标点"));
    click(&mut ctx, &mut target, &mut app, "图块定位");
    assert_eq!(
        app.editor.cursor_snapshot().selected_text.as_deref(),
        Some("8")
    );
    app.editor.set_text(room.into(), false);
    draw(&mut ctx, &mut target, &mut app);
    click(&mut ctx, &mut target, &mut app, "怪物 1");
    draw(&mut ctx, &mut target, &mut app);
    assert!(!shown(&ctx, "怪物贴图"));
    click(&mut ctx, &mut target, &mut app, "图块定位");
    assert_eq!(app.editor.caret().line, 6);
    assert!(contains(&ctx, "特殊被动对象 #7 Box"));
    click(&mut ctx, &mut target, &mut app, "怪物 1");
    app.editor.set_text(
        format!("// moved\n{}", room.replace("112 160", "20 160")),
        false,
    );
    draw(&mut ctx, &mut target, &mut app);
    click(&mut ctx, &mut target, &mut app, "图块定位");
    assert_eq!(app.editor.caret().line, 7);
    click(&mut ctx, &mut target, &mut app, "被动对象 1");
    draw(&mut ctx, &mut target, &mut app);
    click(&mut ctx, &mut target, &mut app, "图块定位");
    assert_eq!(
        app.editor.cursor_snapshot().selected_text.as_deref(),
        Some("`a.til`")
    );
}

#[test]
fn preview_uses_a_visible_idle_before_trying_a_movement_pose() {
    use crate::fixtures::{build_synthetic_npk, build_synthetic_v2_img_with_size};
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("ImagePacks2");
    std::fs::create_dir(&dir).unwrap();
    let img = build_synthetic_v2_img_with_size(40, 40);
    std::fs::write(
        dir.join("sprite_map.npk"),
        build_synthetic_npk(&[("sprite/map/pose.img", &img)]),
    )
    .unwrap();
    let room = "[tile] `a.til`\n[monster] 8 1 0 112 120 0 1 1 `[fixed]` `[normal]`";
    let invalid = "[IMAGE] `map/pose.img` 99";
    let idle = (0..10)
        .map(|i| format!("[FRAME{i}]\n{invalid}\n"))
        .collect::<String>()
        + "[FRAME010]\n[IMAGE] `map/pose.img` 0\n[IMAGE POS] -22 -22";
    let mut app = AradForgeApp::with_prefs(UserPrefs::default());
    app.load_source_sync(Source::Classic(ClassicPack::from_memory_files(
        b"demo".to_vec(),
        1,
        CLASSIC_XOR_KEY,
        TextEncoding::UTF8,
        &[
            ("map/room.map", room.as_bytes()),
            ("map/a.til", b"[image] `` 0"),
            ("monster/monster.lst", b"8 `idle.mob`\n9 `blank.mob`\n10 `dark.mob`"),
            (
                "monster/idle.mob",
                b"[waiting motion] `idle.ani`\n[move motion] `move.ani`",
            ),
            (
                "monster/blank.mob",
                b"[waiting motion] `blank.ani`\n[move motion] `move.ani`",
            ),
            ("monster/idle.ani", idle.as_bytes()),
            ("monster/dark.mob", b"[waiting motion] `dark.ani`\n[move motion] `move.ani`"),
            // The IMG exists and initially has alpha, but pure black emits no light.
            ("monster/dark.ani", b"[FRAME000]\n[IMAGE] `map/pose.img` 0\n[RGBA] 0 0 0 255\n[GRAPHIC EFFECT] `LINEARDODGE`"),
            (
                "monster/blank.ani",
                b"[FRAME000]\n[IMAGE] `map/pose.img` 99",
            ),
            (
                "monster/move.ani",
                b"[FRAME000]\n[IMAGE] `map/pose.img` 0\n[IMAGE POS] -22 -22",
            ),
        ],
    )));
    app.select_file("map/room.map");
    app.session.mount_image_packs(&dir).unwrap();
    let mut ctx = Context::new(app.current_cpui_theme());
    let mut target = Offscreen::new(1080., 760., 1.).unwrap();
    for id in [8, 9, 10] {
        app.editor.set_text(
            room.replace("[monster] 8", &format!("[monster] {id}")),
            false,
        );
        draw(&mut ctx, &mut target, &mut app);
        assert!(shown(&ctx, "怪物贴图"), "missing pose for {id}");
        click(&mut ctx, &mut target, &mut app, "图块定位");
        assert!(contains(&ctx, &format!("怪物 #{id}")));
        assert_eq!(contains(&ctx, "移动姿态替代"), id != 8);
    }
}

#[test]
fn extended_markers_keep_the_layer_and_bad_records_leave_tiles_intact() {
    let mut app = AradForgeApp::with_prefs(UserPrefs::default());
    let room = b"[tile] `a.til`\n[extended tile] `b.til`\n[monster] 1 2\n[passive object] 1 0 0 -2147483648 42 112 420 0";
    app.load_source_sync(Source::Classic(ClassicPack::from_memory_files(
        b"demo".to_vec(),
        1,
        CLASSIC_XOR_KEY,
        TextEncoding::UTF8,
        &[("map/room.map", room)],
    )));
    app.select_file("map/room.map");
    let mut ctx = Context::new(app.current_cpui_theme());
    let mut target = Offscreen::new(1080., 760., 1.).unwrap();
    draw(&mut ctx, &mut target, &mut app);
    assert!(contains(&ctx, "1 段放置数据无效"));
    click(&mut ctx, &mut target, &mut app, "扩展");
    draw(&mut ctx, &mut target, &mut app);
    click(&mut ctx, &mut target, &mut app, "图块定位");
    draw(&mut ctx, &mut target, &mut app);
    assert!(contains(&ctx, "1 列 × 1 行"));
    assert_eq!(
        app.editor.cursor_snapshot().selected_text.as_deref(),
        Some("42")
    );
    assert!(contains(&ctx, "被动对象 #42"));
    click(&mut ctx, &mut target, &mut app, "基础");
    draw(&mut ctx, &mut target, &mut app);
    assert!(!contains(&ctx, "1 列 × 1 行"));
}

#[test]
fn empty_extension_keeps_base_and_screen_anchors_use_visible_frames() {
    use crate::fixtures::{build_synthetic_npk, build_synthetic_v2_img_with_size};
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("ImagePacks2");
    std::fs::create_dir(&dir).unwrap();
    let img = build_synthetic_v2_img_with_size(40, 40);
    std::fs::write(
        dir.join("sprite_map.npk"),
        build_synthetic_npk(&[("sprite/map/pose.img", &img)]),
    )
    .unwrap();
    let sky = (0..10).map(|i| format!("[FRAME{i}]\n[IMAGE] `map/pose.img` 0\n[RGBA] 0 0 0 255\n[GRAPHIC EFFECT] `LINEARDODGE`\n[DELAY] {}\n", 30+i)).collect::<String>() + "[FRAME010]\n[IMAGE] `map/pose.img` 0\n[IMAGE POS] -2 -42";
    let room = "[tile] `a.til`\n[extended tile]\n[/extended tile]\n[background animation]\n[ani info]\n[filename] `Animation/sky.ani`\n[layer] `[distantback]`\n[order] `[below]`\n[screen pos] 0 100\n[/ani info]\n[/background animation]";
    let mut app = AradForgeApp::with_prefs(UserPrefs::default());
    app.load_source_sync(Source::Classic(ClassicPack::from_memory_files(
        b"demo".to_vec(),
        1,
        CLASSIC_XOR_KEY,
        TextEncoding::UTF8,
        &[
            ("map/room/variant/a.map", room.as_bytes()),
            ("map/room/variant/a.til", b"[IMAGE] `map/pose.img` 0"),
            ("map/room/animation/sky.ani", sky.as_bytes()),
        ],
    )));
    app.session.mount_image_packs(&dir).unwrap();
    app.select_file("map/room/variant/a.map");
    let mut ctx = Context::new(app.current_cpui_theme());
    for height in [720., 960.] {
        let mut target = Offscreen::new(1200., height, 1.).unwrap();
        draw(&mut ctx, &mut target, &mut app);
        assert!(shown(&ctx, "图层贴图"));
        assert!(contains(&ctx, "仅基础层"));
        assert!(contains(&ctx, "1 个背景采用上级目录候选"));
        let bounds = |label: &str| {
            ctx.accessibility()
                .nodes
                .iter()
                .find(|(_, n)| n.label() == Some(label))
                .unwrap()
                .1
                .bounds()
                .unwrap()
        };
        let canvas = bounds("图块定位");
        let sky = bounds("背景动画贴图");
        let scale = (canvas.y1 - canvas.y0) / 480.;
        assert!(
            (sky.y0 - canvas.y0 - 60. * scale).abs() < 1.5,
            "{sky:?} {canvas:?}"
        );
    }
}

#[test]
fn tall_base_aligns_the_floor_without_overriding_explicit_offsets() {
    use crate::fixtures::{build_synthetic_npk, build_synthetic_v2_img_with_size};
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("ImagePacks2");
    std::fs::create_dir(&dir).unwrap();
    let frame = |h| {
        let mut img = build_synthetic_v2_img_with_size(224, h);
        img[52..60].fill(0);
        img[60..64].copy_from_slice(&224i32.to_le_bytes());
        img[64..68].copy_from_slice(&h.to_le_bytes());
        img
    };
    let pose = build_synthetic_v2_img_with_size(40, 40);
    let mut broken = frame(560);
    let payload = 32 + i32::from_le_bytes(broken[16..20].try_into().unwrap()) as usize;
    broken[payload..].fill(0); // Keep the frame index and corrupt only the zlib data.
    std::fs::write(
        dir.join("sprite_map.npk"),
        build_synthetic_npk(&[
            ("sprite/map/high.img", &frame(560)),
            ("sprite/map/low.img", &frame(480)),
            ("sprite/map/ext.img", &frame(12)),
            ("sprite/map/pose.img", &pose),
            ("sprite/map/broken.img", &broken),
        ]),
    )
    .unwrap();
    let high = format!(
        "[image] `map/high.img` 0\n[pass type]\n{}",
        "0 ".repeat(14 * 30)
    );
    let mut app = AradForgeApp::with_prefs(UserPrefs::default());
    app.load_source_sync(Source::Classic(ClassicPack::from_memory_files(
        b"demo".to_vec(),
        1,
        CLASSIC_XOR_KEY,
        TextEncoding::UTF8,
        &[
            (
                "map/a.map",
                b"[tile] `high.til`\n[passive object] 7 112 200 0",
            ),
            ("map/high.til", high.as_bytes()),
            (
                "map/low.til",
                high.replace("high.img", "low.img").as_bytes(),
            ),
            ("map/zero.til", format!("{high}\n[img pos] 0").as_bytes()),
            ("map/ext.til", b"[image] `map/ext.img` 0"),
            (
                "map/broken.til",
                high.replace("high.img", "broken.img").as_bytes(),
            ),
            (
                "map/sky.ani",
                b"[FRAME000]\n[IMAGE] `map/pose.img` 0\n[IMAGE POS] -2 -2",
            ),
            (
                "map/explicit.til",
                format!("{high}\n[img pos] 80").as_bytes(),
            ),
            ("passiveobject/passiveobject.lst", b"7 `box.obj`"),
            ("passiveobject/box.obj", b"[basic motion] `box.ani`"),
            (
                "passiveobject/box.ani",
                b"[FRAME000]\n[IMAGE] `map/pose.img` 0\n[IMAGE POS] -22 -42",
            ),
        ],
    )));
    app.session.mount_image_packs(&dir).unwrap();
    app.select_file("map/a.map");
    let mut ctx = Context::new(app.current_cpui_theme());
    let mut target = Offscreen::new(1200., 850., 1.).unwrap();
    for (name, h, feet) in [
        ("high", 560., 400.),
        ("explicit", 560., 400.),
        ("zero", 560., 320.),
        ("low", 480., 320.),
    ] {
        app.editor.set_text(
            format!("[tile] `{name}.til`\n[passive object] 7 112 200 0\n[background animation]\n`sky.ani` `[middleback]` `[below]`\n`sky.ani` `[close]` `upper`\n[/background animation]"),
            false,
        );
        draw(&mut ctx, &mut target, &mut app);
        let bounds = |label: &str| {
            ctx.accessibility()
                .nodes
                .iter()
                .find(|(_, n)| n.label() == Some(label))
                .unwrap()
                .1
                .bounds()
                .unwrap()
        };
        let tile = bounds("图层贴图");
        assert!((bounds("背景动画贴图").y0 - tile.y0).abs() < 1.0);
        let object = bounds("被动对象贴图");
        let scale = (tile.y1 - tile.y0) / h;
        let overlay = ctx
            .accessibility()
            .nodes
            .iter()
            .rfind(|(_, n)| n.label() == Some("背景动画贴图"))
            .unwrap()
            .1
            .bounds()
            .unwrap();
        assert!((overlay.y0 - tile.y0 - (feet - 320.) * scale).abs() < 1.5);
        assert!(
            (object.y1 - tile.y0 - feet * scale).abs() < 1.5,
            "{name}: {object:?} {tile:?}"
        );
    }
    let screen = |y| {
        format!(
            "[ani info]\n[filename] `sky.ani`\n[layer] `[close]`\n[order] `[upper]`\n[screen pos] 0 {y}\n[/ani info]\n"
        )
    };
    // The second base tile reserves 80 pixels of top overhang even if its pixels
    // fail to decode. Only the y=580 background overlaps the extension.
    for name in ["explicit", "broken"] {
        app.editor.set_text(format!("[tile] `low.til` `{name}.til`\n[extended tile] {}\n[other]\n[tile] `unrelated.til`\n[/other]\n[background animation]\n{}{}[/background animation]", "`ext.til` ".repeat(6), screen(500), screen(580)), false);
        draw(&mut ctx, &mut target, &mut app);
        if name == "broken" {
            assert!(contains(&ctx, "1 格缺资源"));
        }
        let check_origins = |ctx: &Context, tile_height: f64, expected: &[f64]| {
            let access = ctx.accessibility();
            let tile = access
                .nodes
                .iter()
                .find(|(_, n)| n.label() == Some("图层贴图"))
                .unwrap()
                .1
                .bounds()
                .unwrap();
            let scale = (tile.y1 - tile.y0) / tile_height;
            let positions: Vec<_> = access
                .nodes
                .iter()
                .filter(|(_, n)| n.label() == Some("背景动画贴图"))
                .map(|(_, n)| n.bounds().unwrap().y0 - tile.y0)
                .collect();
            let near = |drawn: f64, logical: f64| (drawn - logical * scale).abs() < 1.5;
            assert!(
                expected
                    .iter()
                    .all(|&y| positions.iter().any(|&p| near(p, y))),
                "{name}: {positions:?}, scale {scale}"
            );
            assert!(
                positions
                    .iter()
                    .all(|&p| expected.iter().any(|&y| near(p, y))),
                "{name}: {positions:?}, scale {scale}"
            );
        };
        check_origins(&ctx, 480., &[420., 500.]);
        click(&mut ctx, &mut target, &mut app, "扩展");
        draw(&mut ctx, &mut target, &mut app);
        check_origins(&ctx, 12., &[20.]);
        click(&mut ctx, &mut target, &mut app, "合成");
    }
}

#[test]
fn composite_uses_pass_rows_and_keeps_the_placement_across_the_join() {
    use crate::fixtures::{build_synthetic_npk, build_synthetic_v2_img_with_size};
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("ImagePacks2");
    std::fs::create_dir(&dir).unwrap();
    let img = build_synthetic_v2_img_with_size(40, 40);
    std::fs::write(
        dir.join("sprite_map.npk"),
        build_synthetic_npk(&[("sprite/map/pose.img", &img)]),
    )
    .unwrap();
    let base = format!("[image] `` 0\n[pass type]\n{}", "2 ".repeat(14 * 20));
    let room=b"[tile] `a.til`\n[extended tile] `b.til` `c.til` `d.til`\n[passive object] 7 112 240 0\n[background animation]\n`sky.ani` `[middleback]` `[below]`\n[/background animation]";
    let mut app = AradForgeApp::with_prefs(UserPrefs::default());
    app.load_source_sync(Source::Classic(ClassicPack::from_memory_files(
        b"demo".to_vec(),
        1,
        CLASSIC_XOR_KEY,
        TextEncoding::UTF8,
        &[
            ("map/a.map", room),
            ("map/b.map", room),
            ("map/a.til", base.as_bytes()),
            ("map/b.til", b"[image] `` 0"),
            ("map/c.til", b"[image] `` 0"),
            ("map/d.til", b"[image] `` 0"),
            (
                "map/sky.ani",
                b"[FRAME000]\n[IMAGE] `map/pose.img` 0\n[IMAGE POS] 0 0",
            ),
            ("passiveobject/passiveobject.lst", b"7 `box.obj`"),
            ("passiveobject/box.obj", b"[basic motion] `box.ani`"),
            (
                "passiveobject/box.ani",
                b"[FRAME000]\n[IMAGE] `map/pose.img` 0\n[IMAGE POS] -22 -22",
            ),
        ],
    )));
    app.session.mount_image_packs(&dir).unwrap();
    app.select_file("map/a.map");
    let mut ctx = Context::new(app.current_cpui_theme());
    let mut target = Offscreen::new(1200., 850., 1.).unwrap();
    draw(&mut ctx, &mut target, &mut app);
    assert!(shown(&ctx, "224 × 720 px"));
    assert!(shown(&ctx, "背景动画贴图"));
    let actors: Vec<_> = ctx
        .accessibility()
        .nodes
        .iter()
        .filter(|(_, n)| n.label() == Some("被动对象贴图"))
        .map(|(_, n)| n.bounds().unwrap())
        .collect();
    assert_eq!(actors.len(), 1);
    let canvas = ctx
        .accessibility()
        .nodes
        .iter()
        .find(|(_, n)| n.label() == Some("图块定位"))
        .unwrap()
        .1
        .bounds()
        .unwrap();
    let join = (canvas.y0 + canvas.y1) / 2.;
    assert!(actors[0].y0 < join && actors[0].y1 > join);
    click(&mut ctx, &mut target, &mut app, "图块定位");
    assert_eq!(
        app.editor.cursor_snapshot().selected_text.as_deref(),
        Some("7")
    );
    click(&mut ctx, &mut target, &mut app, "背景贴图");
    draw(&mut ctx, &mut target, &mut app);
    assert!(!shown(&ctx, "背景动画贴图"));
    click(&mut ctx, &mut target, &mut app, "扩展");
    draw(&mut ctx, &mut target, &mut app);
    assert!(shown(&ctx, "224 × 360 px"));
    app.select_file("map/b.map");
    draw(&mut ctx, &mut target, &mut app);
    assert!(shown(&ctx, "224 × 720 px"));
}

#[test]
#[ignore = "requires a local PVF, mounted image packs, entry and output directory"]
fn real_tile_png() {
    let root = std::path::PathBuf::from(std::env::var_os("ARAD_TILE_ROOT").unwrap());
    let opened = std::time::Instant::now();
    let source = Source::open(&root.join("Script.pvf"), EncodingChoice::Auto).unwrap();
    let open_ms = opened.elapsed().as_millis();
    let mut app = AradForgeApp::with_prefs(UserPrefs::default());
    app.load_source_sync(source);
    let mounted = std::time::Instant::now();
    app.session
        .mount_image_packs(&root.join("ImagePacks2"))
        .unwrap();
    println!(
        "open={open_ms} ms image mount={} ms",
        mounted.elapsed().as_millis()
    );
    let mut ctx = Context::new(app.current_cpui_theme());
    let mut target = Offscreen::new(1320., 920., 1.).unwrap();
    let timeout = std::time::Duration::from_secs(30);
    for (i, entry) in std::env::var("ARAD_TILE_ENTRIES")
        .unwrap()
        .split(';')
        .enumerate()
    {
        let started = std::time::Instant::now();
        app.session.expand_ancestors(entry);
        app.select_file(entry);
        draw_until_ready(&mut ctx, &mut target, &mut app, timeout);
        let ready_ms = started.elapsed().as_millis();
        if let Ok(title) = std::env::var("ARAD_TILE_TITLE") {
            assert!(shown(&ctx, &title), "missing map title: {entry}");
        }
        if let Ok(title) = std::env::var("ARAD_TILE_HIDE_TITLE") {
            assert!(!shown(&ctx, &title), "unexpected map title: {entry}");
        }
        if std::env::var_os("ARAD_TILE_MEASURE_FRAMES").is_some() {
            let mut frames = [0; 30];
            for frame in &mut frames {
                let started = std::time::Instant::now();
                ctx.frame(&mut target, &mut app);
                *frame = started.elapsed().as_micros();
            }
            frames.sort_unstable();
            println!(
                "{entry}: ready={ready_ms} ms frame median={} us p95={} us",
                frames[15], frames[28]
            );
        }
        let output = std::env::var("ARAD_TILE_OUT").unwrap();
        screenshot(&mut target, format!("{output}-{i}.png"));
        let count = |name: &str| {
            ctx.accessibility()
                .nodes
                .iter()
                .filter(|(_, n)| n.label() == Some(name))
                .count()
        };
        println!(
            "{entry}: tiles={} background={} objects={} monsters={}",
            count("图层贴图"),
            count("背景动画贴图"),
            count("被动对象贴图"),
            count("怪物贴图")
        );
        if std::env::var_os("ARAD_TILE_REQUIRE_BACKGROUND").is_some() {
            assert!(shown(&ctx, "背景动画贴图"), "missing background: {entry}");
        }
        if std::env::var_os("ARAD_TILE_REQUIRE_ACTORS").is_some() && entry.ends_with(".map") {
            assert!(shown(&ctx, "被动对象贴图"), "no object texture: {entry}");
            assert!(shown(&ctx, "怪物贴图"), "no monster texture: {entry}");
        }
        assert!(
            shown(&ctx, "图层贴图")
                || contains(&ctx, "格 · 透明层")
                || (contains(&ctx, "基础层无图块") && shown(&ctx, "背景动画贴图")),
            "no texture: {entry}"
        );
        if entry.ends_with(".map") && contains(&ctx, "仅基础层") {
            assert!(shown(&ctx, "图层贴图"));
        } else if entry.ends_with(".map") && shown(&ctx, "扩展") {
            assert!(contains(&ctx, "列 · 基础 +"), "not combined: {entry}");
            click(&mut ctx, &mut target, &mut app, "基础");
            draw_until_ready(&mut ctx, &mut target, &mut app, timeout);
            screenshot(&mut target, format!("{output}-{i}-base.png"));
            click(&mut ctx, &mut target, &mut app, "扩展");
            draw_until_ready(&mut ctx, &mut target, &mut app, timeout);
            screenshot(&mut target, format!("{output}-{i}-ext.png"));
            assert!(shown(&ctx, "图层贴图"), "no extended texture: {entry}");
            assert!(contains(&ctx, " 列 × "), "missing grid dimensions: {entry}");
        } else if entry.ends_with(".bm") {
            assert!(shown(&ctx, "32 格 · NPK"));
            if entry.ends_with("/2.bm") {
                // Position 15 in the end-first coordinate list is the 18th script pair.
                let r = ctx
                    .accessibility()
                    .nodes
                    .iter()
                    .find_map(|(_, n)| {
                        (n.label() == Some("图块定位"))
                            .then(|| n.bounds())
                            .flatten()
                    })
                    .unwrap();
                let scale = (r.y1 - r.y0) / 600.;
                ctx.input.pointer = Some((
                    ((r.x0 + r.x1) * 0.5 + (72.5 - 400.) * scale) as f32,
                    (r.y0 + 351.5 * scale) as f32,
                ));
                ctx.frame(&mut target, &mut app);
                ctx.input.down = true;
                ctx.input.pressed = true;
                ctx.frame(&mut target, &mut app);
                ctx.input.down = false;
                ctx.input.released = true;
                ctx.frame(&mut target, &mut app);
                let selected = app.editor.cursor_snapshot().selected_text.unwrap();
                assert_eq!(
                    selected.split_whitespace().collect::<Vec<_>>(),
                    ["12", "-3"]
                );
                ctx.input.pointer = None;
            }
        }
    }
}

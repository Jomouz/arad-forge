// SPDX-License-Identifier: GPL-3.0-only
use arad_forge::core::{
    archive::{Source, classic::ClassicPack, crypto::CLASSIC_XOR_KEY},
    game_data::{GameIndex, PlacementKind, Reference, ReferenceKind, Visual},
    script::{structure::analyze, syntax::line_string_states},
    text::TextEncoding,
};

const ROOM: &str = "[passive object]\n7 0 0 -980 8 231 230 0 // 456\n[/passive object]\n[monster]\n7 1 0 1127 236 0 1 1\n`[fixed]`\n`[NPC]` 55 `[boss]` 9 0 20 3 4 5 1 1 `[ratio]` `[normal]`\n[/monster]";

fn at(text: &str, needle: &str) -> Option<Reference> {
    let lines: Vec<_> = text.lines().map(str::to_owned).collect();
    let doc = analyze(&lines, &line_string_states(&lines));
    let (line, col) = lines
        .iter()
        .enumerate()
        .find_map(|(i, s)| Some((i, s.find(needle)?)))?;
    Reference::at(&lines, &doc.sections, line, col)
}

#[test]
fn only_record_ids_link_across_lines_and_version_specific_tails() {
    let link = at(ROOM, "7 1").unwrap();
    assert!(link.accepts("map/room.map") && !link.accepts("monster/main.mob"));
    let p = link.placement.unwrap();
    assert_eq!((p.x, p.y, p.z), (1127, 236, Some(0)));
    assert!(matches!(
        p.kind,
        PlacementKind::Monster {
            mode: "fixed",
            rank: "boss",
            npc: Some(55),
            ..
        }
    ));
    assert_eq!(at(ROOM, "9 0").unwrap().id, 9);
    assert_eq!(at(ROOM, "8 231").unwrap().id, 8);
    for needle in ["231", "456", "-980", "1127", "55", "236", "1 0 1127"] {
        assert!(at(ROOM, needle).is_none(), "{needle}");
    }
    let text = "[monster condition] 15 0 2 4 5 6 1 1 `[half]` `[super champion]` 2 `[a]` `[b]`\n16 0 1 2 3 4 1 1 `[fixed]` `[champion]` 0";
    assert!(matches!(
        at(text, "15").unwrap().placement.unwrap().kind,
        PlacementKind::Monster {
            conditional: true,
            modifiers: 2,
            ..
        }
    ));
    assert_eq!(at(text, "16").unwrap().id, 16);
    assert!(at(text, "2 `[a]").is_none());
}

#[test]
fn counted_events_and_old_npc_rows_do_not_shift_later_ids() {
    let tail = "[special passive object] 88 12 34 0 0 `[hellparty]` 55 50 1 `[/hellparty]`";
    assert_eq!(at(tail, "88").unwrap().id, 88);
    assert!(at(tail, "55").is_none());
    let text = "[special passive object]\n33 1 2 3 2\n`[monster]` 18 4 1 3 -1 `[hellparty]` 41 11 1 `[/hellparty]` 34 11 12 13 0";
    assert_eq!(at(text, "34").unwrap().kind, ReferenceKind::PassiveObject);
    for n in ["18", "41", "11"] {
        assert!(at(text, n).is_none());
    }
    for (s, z) in [
        ("[NPC] 2 `[left]` 10 11 3 `[right]` 12 13", None),
        ("[NPC] 2 `[left]` 10 11 1 3 `[right]` 12 13 0", Some(0)),
    ] {
        let link = at(s, "3 `").unwrap();
        assert!(link.accepts("map/a.map") && !link.accepts("itemshop/a.shp"));
        assert_eq!(link.placement.unwrap().z, z);
    }
    assert!(!at("[npc] 7", "7").unwrap().accepts("a.map"));
}

#[test]
fn malformed_map_operands_do_not_link_or_leak_into_next_section() {
    for s in [
        "[passive object] 77 0 1 0 2",
        "[passive object] 77 1.0 2 3",
        "[passive object] 77 0x10 1 2",
        "[monster] 77 1 1 2 3 4 1 1 `[fixed]` `[champion]` 9999999",
        "[monster] 77 1 1 2 3 4 1 1 `[fixed]` `[unknown]`",
        "[special passive object] 77 1 2 3 1 `[hellparty]` 1 2 3",
        "[passive object] 1 0 1 2 [/passive object] 77 0 1 2",
    ] {
        assert!(at(s, "77").is_none(), "{s}");
    }
    assert!(at("[passive object] -1 0 2 3", "-1").is_none());
    assert_eq!(
        at(
            &format!("[passive object]\n{}77 1 2 3", "1 0 2 3\n".repeat(350)),
            "77"
        )
        .unwrap()
        .id,
        77
    );
}

fn source() -> Source {
    Source::Classic(ClassicPack::from_memory_files(
        b"demo".to_vec(),
        1,
        CLASSIC_XOR_KEY,
        TextEncoding::UTF8,
        &[
            ("map/room.map", ROOM.as_bytes()),
            ("passiveobject/passiveobject.lst", b"7 `prop.obj`"),
            (
                "passiveobject/prop.obj",
                b"[name] `Prop`\n[basic motion] `idle.ani`",
            ),
            (
                "passiveobject/idle.ani",
                b"[FRAME000]\n[IMAGE] `map/prop.img` 3\n[DELAY] 50",
            ),
            ("monster/monster.jpn.lst", b"7 `test.mob`"),
            (
                "monster/test.mob",
                b"[name] `Guard`\n[face image] `face.img` 4\n[waiting action] `action/idle.act`",
            ),
            (
                "monster/action/idle.act",
                b"[MOTION]\n[BASE ANI] `../idle.ani`\n[/MOTION]",
            ),
            (
                "monster/idle.ani",
                b"[FRAME000]\n[IMAGE] `monster/test.img` 1\n[DELAY] 70",
            ),
        ],
    ))
}

#[test]
fn map_cards_isolate_namespaces_and_follow_action_relative_paths() {
    let s = source();
    let index = GameIndex::build(&s);
    let view = |needle| Visual::for_reference(&s, &index, &at(ROOM, needle).unwrap());
    let obj = view("7 0");
    assert_eq!(obj.rows[0].name, "Prop");
    assert!(obj.rows[0].detail.contains("-980"));
    assert_eq!(obj.rows[1].icon.as_ref().unwrap().frame, 3);
    let mob = view("7 1");
    assert_eq!(mob.title, "固定怪物 · BOSS");
    assert_eq!(mob.rows[0].name, "Guard");
    assert_eq!(mob.rows[0].icon.as_ref().unwrap().frame, 4);
    assert_eq!(mob.rows[1].path.as_deref(), Some("monster/idle.ani"));
    assert_eq!(mob.rows[1].icon.as_ref().unwrap().frame, 1);
    assert_eq!(view("9 0").rows[0].name, "未登记");
}

#[cfg(feature = "gui")]
#[test]
fn map_hover_and_f12_offscreen() {
    check_editor(source(), "map/room.map", 7, ReferenceKind::Monster, None);
}

#[cfg(feature = "gui")]
#[test]
#[ignore = "requires a local PVF, ImagePacks2 and PNG destination"]
fn map_real_offscreen() {
    use arad_forge::core::text::EncodingChoice;
    let arg = |s| std::env::var(s).unwrap();
    let root = std::path::PathBuf::from(arg("ARAD_MAP_ROOT"));
    let source = Source::open(&root.join("Script.pvf"), EncodingChoice::Auto).unwrap();
    let kind = if arg("ARAD_MAP_KIND") == "monster" {
        ReferenceKind::Monster
    } else {
        ReferenceKind::PassiveObject
    };
    check_editor(
        source,
        &arg("ARAD_MAP_ENTRY"),
        arg("ARAD_MAP_ID").parse().unwrap(),
        kind,
        Some(root),
    );
}

#[cfg(feature = "gui")]
fn check_editor(
    source: Source,
    path: &str,
    id: i32,
    kind: ReferenceKind,
    root: Option<std::path::PathBuf>,
) {
    use arad_forge::{
        core::{game_data::MapPlacement, script::buffer::Pos},
        service::UserPrefs,
        ui::{
            AradForgeApp,
            widgets::{HoverTarget, code_editor::MediaHoverFrames},
        },
    };
    use cpui::{Context, Key, Offscreen};
    use std::time::{Duration, Instant};
    let mut app = AradForgeApp::with_prefs(UserPrefs::default());
    app.load_source_sync(source);
    if let Some(root) = &root {
        app.session
            .mount_image_packs(&root.join("ImagePacks2"))
            .unwrap();
    }
    app.set_layout_preset(false, false);
    app.select_file(path);
    let mut ctx = Context::new(app.current_cpui_theme());
    let mut target = Offscreen::new(1280., 920., 1.).unwrap();
    for _ in 0..3 {
        ctx.frame(&mut target, &mut app);
    }
    let lines = app.editor.lines();
    let outline = app.editor.outline();
    let p = outline
        .iter()
        .filter(|s| matches!(s.norm.as_str(), "monster" | "passive object"))
        .flat_map(|s| MapPlacement::parse(lines, s).unwrap())
        .find(|p| p.id == id && p.clone().reference().unwrap().kind == kind)
        .unwrap();
    let (line, col) = (p.line, p.col);
    let link = Reference::at(lines, outline, line, col).unwrap();
    app.editor.goto_line(line);
    let hover = HoverTarget::MediaRef {
        raw: id.to_string(),
        frames: MediaHoverFrames::Records(link.into()),
        line,
        range: col..col + id.to_string().len(),
    };
    let until = Instant::now() + Duration::from_secs(60);
    loop {
        app.editor
            .force_hover_for_preview(hover.clone(), (620., 155.));
        ctx.frame(&mut target, &mut app);
        let present = |label: &str| {
            ctx.accessibility()
                .nodes
                .iter()
                .any(|(_, n)| n.label() == Some(label) || n.value() == Some(label))
        };
        if present("播放") && !present("正在读取图像…") {
            break;
        }
        assert!(Instant::now() < until, "missing preview");
        std::thread::sleep(Duration::from_millis(15));
    }
    if root.is_some() {
        super::ui_cash_shop::screenshot(&mut target, std::env::var_os("ARAD_MAP_PNG").unwrap());
    } else {
        super::ui_cash_shop::click(&mut ctx, &mut target, &mut app, "播放");
        ctx.frame(&mut target, &mut app);
        assert_eq!(
            app.session.selected_path.as_deref(),
            Some("monster/idle.ani")
        );
        assert!(
            ctx.accessibility()
                .nodes
                .iter()
                .any(|(_, node)| { node.label() == Some("指定 ImagePacks2 目录…") }),
            "text animation should open in the viewer, not the source tab"
        );
        app.select_file(path);
        ctx.frame(&mut target, &mut app);
    }
    ctx.input.push_key(Key::Escape);
    ctx.frame(&mut target, &mut app);
    super::ui_cash_shop::click(&mut ctx, &mut target, &mut app, "文件编辑器");
    let pos = Pos::new(line, col);
    app.editor.select_range(pos, pos);
    ctx.input.push_key(Key::F12);
    ctx.frame(&mut target, &mut app);
    let ext = if kind == ReferenceKind::Monster {
        ".mob"
    } else {
        ".obj"
    };
    assert!(app.session.selected_path.as_deref().unwrap().ends_with(ext));
}

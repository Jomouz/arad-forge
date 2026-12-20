// SPDX-License-Identifier: GPL-3.0-only
use super::fixtures::{build_synthetic_npk, build_synthetic_v2_img};
use arad_forge::core::{
    archive::{Source, classic::ClassicPack, crypto::CLASSIC_XOR_KEY},
    game_data::{Detail, Document, GameIndex, Reference, ReferenceKind, View, Visual},
    media::ImagePackLibrary,
    script::{structure::analyze, syntax::line_string_states},
    text::TextEncoding,
};

fn reference(text: &str, needle: &str) -> Option<Reference> {
    let lines: Vec<_> = text.lines().map(String::from).collect();
    let structure = analyze(&lines, &line_string_states(&lines));
    let (i, col) = lines
        .iter()
        .enumerate()
        .find_map(|(i, line)| Some((i, line.find(needle)?)))?;
    Reference::at(&lines, &structure.sections, i, col)
}

#[test]
fn numeric_references_obey_column_scope_and_repeated_blocks() {
    let text = "[Apc]\n1\n[avatar]\n`[hat avatar]` 101 `[hair avatar]`\n102 // 99\n[/avatar]\n[/Apc]\n[Apc]\n2\n[avatar] `[coat avatar]` 103 [/avatar]\n[/Apc]";
    let link = reference(text, "102").unwrap();
    assert_eq!(link.members, [101, 102]);
    assert!(link.accepts("localization/costumes.etc"));
    assert!(!link.accepts("cashshop/catalog.shp"));
    assert_eq!(reference(text, "103").unwrap().members, [103]);
    assert!(reference(text, "99").is_none());
    let gear = "[equipment] 201 3 4 202 1 0 [/equipment]";
    assert_eq!(reference(gear, "202").unwrap().members, [201, 202]);
    assert!(reference(gear, "3").is_none());
    assert!(reference("[quick item] 201 23", "23").is_none());
    assert!(reference("[quick item] 201 23 202", "201").is_none());
    assert!(reference("[set item master] -1", "-1").is_none());
    assert!(reference("[set item] 23.5", "23").is_none());
    assert!(reference("[avatar] 12 13 25", "12").is_none());
    assert!(reference("[equipment] 200 50000 1", "200").is_none());
    assert!(reference("[grade] 201", "201").is_none());
    let shop = reference("[item list] 201 -2 202", "202").unwrap();
    assert!(shop.accepts("itemshop/normal.shp"));
    assert!(!shop.accepts("cashshop/sale.shp"));
}

#[test]
fn localized_quest_and_late_reward_discriminators_use_the_correct_columns() {
    use ReferenceKind::*;
    let text = "[타입] `구해오기`\n[정수 자료] 301 11 [/정수 자료]\n\
        [몬스터 보상 아이템] 601 -1 -1 302 12 80 14\n\
        [클리어 보상 아이템] 701 -1 303 13 90 15\n\
        [보상 정수 자료] 304 18 0 999\n[보상 타입] `아이템`";
    for (value, kind) in [
        (301, QuestRequired),
        (601, QuestMonster),
        (302, QuestDrop),
        (303, QuestDrop),
        (304, QuestReward),
    ] {
        assert_eq!(
            reference(text, &value.to_string()),
            Some(Reference::single(kind, value))
        );
    }
    for value in ["11", "12", "13", "701", "999"] {
        assert!(reference(text, value).is_none(), "{value}");
    }
    assert!(
        reference(
            "[reward int data] 305 1\n[reward type] `[item]`\n[reward type] `[grow type]`",
            "305"
        )
        .is_none()
    );
    assert!(reference("[clear reward item] 1 2 305 4 5", "305").is_none());
}

#[test]
fn quest_references_follow_typed_records_not_quantities_or_gold() {
    use ReferenceKind::*;
    let text = "[monster reward item] // 555\n500 86 4 4013 1 70 5\n501 -1 -1\n4439 2 71 6\n[/monster reward item]\n\
        [type] `[seeking]` // hint\n[sub type] 0\n[int data] 4020 19 4021 20 [/int data]\n\
        [reward type]\n`[item]`\n[reward int data]\n1064 21\n0 9000\n[/reward int data]\n\
        [reward selection int data] 3037 `[job]` 8 -1 22 3038 `[job]` 9 -1 23";
    for (needle, kind) in [
        ("500", QuestMonster),
        ("501", QuestMonster),
        ("4013", QuestDrop),
        ("4439", QuestDrop),
        ("4020", QuestRequired),
        ("4021", QuestRequired),
        ("1064", QuestReward),
        ("3037", QuestReward),
        ("3038", QuestReward),
    ] {
        let link = reference(text, needle).unwrap();
        assert_eq!(link, Reference::single(kind, needle.parse().unwrap()));
        assert!(link.accepts("quest/a.qst") && link.accepts("n_quest/b.qst"));
        assert!(!link.accepts("map/a.map") && !link.accepts("itemshop/a.shp"));
    }
    for needle in [
        "555", "86", "70", "71", "19", "21", "0 9000", "9000", "8 -1 22", "23",
    ] {
        assert!(reference(text, needle).is_none(), "{needle}");
    }
    for bad in [
        "[type] `[condition under clear]`\n[int data] 101 2",
        "[reward type] `[grow type]`\n[reward int data] 101 2",
        "[monster reward item] 101 -1 -1 2 1 50",
        "[int data] 101 3",
        "[type] `[seeking]`\n[int data] 101 1 200",
        "[enemy reward item] 101 2 1 3 4 1 50 5",
    ] {
        assert!(reference(bad, "101").is_none(), "{bad}");
    }
    assert_eq!(
        reference("[type] `[hunt monster]`\n[int data] 1 2 101 4", "101")
            .unwrap()
            .kind,
        QuestMonster
    );
    assert_eq!(
        reference("[enemy reward item] 104 1 -1 -1 101 1 50 5", "101")
            .unwrap()
            .kind,
        QuestDrop
    );
}

pub(super) fn fixture() -> Source {
    with_animation(b"[FRAME000]\n[IMAGE] `map/shop.img` 4\n[DELAY] 80")
}

fn with_animation(animation: &[u8]) -> Source {
    let files: &[(&str, &[u8])] = &[
        (
            "equipment/equipment.lst",
            b"101 `main.equ`\n102 `part.equ`\n103 `cycle.equ`\n\
            104 `character/mage/avatar/cap/test.equ`",
        ),
        (
            "equipment/main.equ",
            b"[name] `Base`\n[set name] `Blue`\n[set item] 102 999 [/set item]\n\
            [piece set ability] 2\n[HP MAX] 20\n[if]\n[physical attack] 100\n[/if]\n\
            [/piece set ability]\n[price] 500",
        ),
        (
            "equipment/part.equ",
            b"[name] `Member`\n[set item master] 101",
        ),
        (
            "equipment/cycle.equ",
            b"[name] `Cycle`\n[set item master] 103",
        ),
        ("equipment/unrelated.equ", b"[set item master] 104"),
        (
            "equipment/character/mage/avatar/cap/test.equ",
            b"[name] `Hat`\n[equipment type] `[hat avatar]` 0\n\
            [animation job] `[mage]`\n[variation] 4 2\n[layer variation] 2000 `cap_c`\n\
            [layer variation] 2000 `cap_c`\n[animation job] `[other]`\n[variation] 7 1\n\
            [layer variation] 2200 `invalid_0`",
        ),
        (
            "equipment/character/mage.lay",
            b"[waiting motion] `%s/Wait.ani`",
        ),
        (
            "character/mage/animation/wait.ani",
            b"[FRAME000]\n\
            [IMAGE] `Character/Mage/Equipment/Avatar/skin/mg_body%04d.img` 1\n[DELAY] 60",
        ),
        ("stackable/stackable.lst", b"102 `other.stk`"),
        ("stackable/other.stk", b"[name] `Not equipment`"),
        ("npc/npc.lst", b"7 `vendor.npc`"),
        (
            "npc/vendor.npc",
            b"[field name] `Vendor`\n[popup face] `face.img` 5\n\
            [small face] `face.img` 1\n[talk animation] `Animation/talk.ani`\n[field animation] `Animation/idle.ani`\n[field animation] `animation/IDLE.ANI`",
        ),
        ("npc/animation/idle.ani", animation),
        ("npc/animation/talk.ani", b"[FRAME000]\n[IMAGE] `map/shop.img` 0"),
    ];
    Source::Classic(ClassicPack::from_memory_files(
        b"demo".to_vec(),
        1,
        CLASSIC_XOR_KEY,
        TextEncoding::UTF8,
        files,
    ))
}

#[test]
fn sets_keep_their_owner_missing_rows_and_equipment_namespace() {
    let s = fixture();
    let index = GameIndex::build(&s);
    let load = |id| {
        let path = &index.equipment(id).unwrap().path;
        let Detail::Item(item) = Document::load(&s, path, View::Item).unwrap().detail else {
            unreachable!()
        };
        assert!(!item.attributes.iter().any(|(label, _)| label == "物理攻击"));
        Visual::for_set(&s, &index, path, item.set.as_deref().unwrap())
    };
    for id in [101, 102] {
        let v = load(id);
        assert_eq!(v.title, "Blue");
        assert_eq!(
            v.rows.iter().filter_map(|r| r.id).collect::<Vec<_>>(),
            [101, 102, 999]
        );
        assert_eq!(v.rows[1].name, "Member");
        assert!(v.rows[2].path.is_none());
        assert_eq!(v.bonuses, ["2 件 · [hp max] 20"]);
    }
    assert!(load(103).warning.is_some());
    let path = "equipment/unrelated.equ";
    let Detail::Item(unrelated) = Document::load(&s, path, View::Item).unwrap().detail else {
        unreachable!()
    };
    let stale = Visual::for_set(&s, &index, path, unrelated.set.as_deref().unwrap());
    assert!(stale.warning.is_some() && stale.outfit.is_none());
    let npc = Visual::npc(&s, &index, 7);
    assert_eq!(npc.rows[0].name, "Vendor");
    assert_eq!(npc.rows[1].name, "小头像");
    assert_eq!(npc.rows[2].name, "对话头像");
    assert_eq!(npc.rows[3].path.as_deref(), Some("npc/animation/idle.ani"));
    assert_eq!(npc.rows[3].icon.as_ref().unwrap().frame, 4);
    assert_eq!(npc.rows.len(), 5);
    assert_eq!(npc.rows[4].path.as_deref(), Some("npc/animation/talk.ani"));
}

#[test]
fn legacy_set_effects_stop_before_the_master_and_stay_out_of_base_stats() {
    let path = "equipment/set.equ";
    let source = Source::Classic(ClassicPack::from_memory_files(
        b"demo".to_vec(), 1, CLASSIC_XOR_KEY, TextEncoding::UTF8,
        &[(path, b"[set item] 2 3 [/set item]\n[set ability]\n[strength] +12\n[set item master] -1\n[strength] 3")],
    ));
    let Detail::Item(item) = Document::load(&source, path, View::Item).unwrap().detail else {
        unreachable!()
    };
    assert_eq!(item.attributes, [("力量".into(), "3".into())]);
    assert_eq!(item.set.unwrap().bonuses, ["套装 · [strength] 12"]);
}

#[test]
fn outfit_uses_real_motion_variant_offsets_and_linked_frames() {
    let s = fixture();
    let index = GameIndex::build(&s);
    let v = Visual::for_reference(&s, &index, &Reference::single(ReferenceKind::Outfit, 104));
    let temp = tempfile::tempdir().unwrap();
    let body = build_synthetic_v2_img();
    let mut cap = body.clone();
    cap[52..56].copy_from_slice(&(-1_i32).to_le_bytes());
    let bytes = build_synthetic_npk(&[
        (
            "sprite/character/mage/equipment/avatar/skin/mg_body0000.img",
            &body,
        ),
        (
            "sprite/character/mage/equipment/avatar/cap/mg_cap0402c.img",
            &cap,
        ),
    ]);
    std::fs::write(
        temp.path()
            .join("sprite_character_mage_equipment_avatar.npk"),
        bytes,
    )
    .unwrap();
    let packs = ImagePackLibrary::open(temp.path()).unwrap();
    let img = v.outfit.unwrap().render(&packs).unwrap();
    assert_eq!(
        (img.layers, img.expected, img.width, img.height),
        (2, 2, 7, 4)
    );
    assert_eq!(&img.rgba[..4], &[255, 0, 0, 255]);
}

#[test]
fn outfit_composites_default_clothes_and_supports_early_chr_format() {
    let source = Source::Classic(ClassicPack::from_memory_files(
        b"demo".to_vec(),
        1,
        CLASSIC_XOR_KEY,
        TextEncoding::UTF8,
        &[
            (
                "character/swordman/swordman.chr",
                b"[waiting motion] `Animation/Stay.ani`",
            ),
            (
                "character/swordman/animation/stay.ani",
                b"[FRAME000]\n[IMAGE] `Character/Swordman/sm_body.img` 0\n[DELAY] 60",
            ),
            (
                "equipment/character/swordman/avatar/cap/hat.equ",
                b"[name] `Hat`\n[equipment type] `[hat avatar]` 0\n[variation] 1 0\n[LAYER] 2500\n[waiting motion] `cap_c/Stay.ani`",
            ),
            (
                "equipment/character/swordman/avatar/cap/cap_c/stay.ani",
                b"[FRAME000]\n[IMAGE] `Character/Swordman/Equipment/Avatar/cap/sm_cap%02d%02dc.img` 0",
            ),
            (
                "equipment/character/swordman/avatar/coat/acoat_default.equ",
                b"[name] `Default Coat`\n[equipment type] `[coat avatar]` 0\n[variation] 0 0\n[LAYER] 1800\n[waiting motion] `coat_a/Stay.ani`",
            ),
            (
                "equipment/character/swordman/avatar/coat/coat_a/stay.ani",
                b"[FRAME000]\n[IMAGE] `Character/Swordman/Equipment/Avatar/coat/sm_coat%02d%02da.img` 0",
            ),
        ],
    ));
    let v = Visual::single_avatar(&source, "equipment/character/swordman/avatar/cap/hat.equ");
    let temp = tempfile::tempdir().unwrap();
    let img_bytes = build_synthetic_v2_img();
    let npk = build_synthetic_npk(&[
        ("sprite/character/swordman/sm_body.img", &img_bytes),
        (
            "sprite/character/swordman/equipment/avatar/cap/sm_cap0100c.img",
            &img_bytes,
        ),
        (
            "sprite/character/swordman/equipment/avatar/coat/sm_coat0000a.img",
            &img_bytes,
        ),
    ]);
    std::fs::write(temp.path().join("sprite_character_swordman.npk"), npk).unwrap();
    let packs = ImagePackLibrary::open(temp.path()).unwrap();
    let rendered = v
        .outfit
        .expect("early plain-text avatar outfit")
        .render(&packs)
        .unwrap();
    // body + hat + default coat = 3 layers (character is clothed, not naked!)
    assert_eq!((rendered.layers, rendered.expected), (3, 3));
}

#[cfg(feature = "gui")]
#[test]
fn npc_browser_and_typed_item_cards_work_without_image_packs() {
    use super::ui_cash_shop::click;
    use arad_forge::{
        service::UserPrefs,
        ui::{
            AradForgeApp,
            widgets::{HoverTarget, code_editor::MediaHoverFrames},
        },
    };
    use cpui::{Context, Key, Offscreen};
    use std::time::{Duration, Instant};
    let mut app = AradForgeApp::with_prefs(UserPrefs::default());
    let mut animation = String::from("[LOOP] 0\n");
    for (i, x) in [0, 2, 0, 2, 4, 6].into_iter().enumerate() {
        animation.push_str(&format!(
            "[FRAME{i:03}]\n[IMAGE] `map/shop.img` 0\n[IMAGE POS] {x} 0\n[DELAY] 80\n"
        ));
    }
    app.load_source_sync(with_animation(animation.as_bytes()));
    app.set_layout_preset(false, false);
    app.select_file("equipment/part.equ");
    let mut ctx = Context::new(app.current_cpui_theme());
    let mut target = Offscreen::new(960., 680., 1.).unwrap();
    let present = |ctx: &Context, label: &str| {
        ctx.accessibility()
            .nodes
            .iter()
            .any(|(_, n)| n.label() == Some(label) || n.value() == Some(label))
    };
    for _ in 0..3 {
        ctx.frame(&mut target, &mut app);
    }
    let col = app.editor.lines()[1].find("101").unwrap();
    let link = Reference::at(app.editor.lines(), app.editor.outline(), 1, col).unwrap();
    let hover = HoverTarget::MediaRef {
        raw: link.id.to_string(),
        frames: MediaHoverFrames::Records(link.into()),
        line: 1,
        range: col..col + 3,
    };
    let until = Instant::now() + Duration::from_secs(8);
    loop {
        app.editor
            .force_hover_for_preview(hover.clone(), (175., 45.));
        ctx.frame(&mut target, &mut app);
        if present(&ctx, "102 · Member") {
            break;
        }
        assert!(Instant::now() < until, "missing linked item");
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(present(&ctx, "Blue") && present(&ctx, "999 · 未登记"));
    ctx.input.push_key(Key::Escape);
    ctx.frame(&mut target, &mut app);
    click(&mut ctx, &mut target, &mut app, "文件编辑器");
    let pos = arad_forge::core::script::buffer::Pos::new(1, col + 1);
    app.editor.select_range(pos, pos);
    ctx.input.push_key(Key::F12);
    ctx.frame(&mut target, &mut app);
    assert_eq!(
        app.session.selected_path.as_deref(),
        Some("equipment/main.equ")
    );
    ctx.frame(&mut target, &mut app);
    click(&mut ctx, &mut target, &mut app, "可视化");
    ctx.frame(&mut target, &mut app);
    click(&mut ctx, &mut target, &mut app, "NPC 图鉴");
    ctx.frame(&mut target, &mut app);
    assert!(present(&ctx, "小头像") && present(&ctx, "对话头像") && present(&ctx, "播放"));
    click(&mut ctx, &mut target, &mut app, "播放");
    ctx.frame(&mut target, &mut app);
    assert_eq!(
        app.session.selected_path.as_deref(),
        Some("equipment/main.equ")
    );
    assert!(present(&ctx, "NPC 图鉴") && present(&ctx, "播放"));
    let dir = tempfile::tempdir().unwrap();
    let pack = dir.path().join("sprite_map.npk");
    std::fs::write(
        &pack,
        build_synthetic_npk(&[("sprite/map/shop.img", &build_synthetic_v2_img())]),
    )
    .unwrap();
    app.session.media.auto_mount(Some(&pack), None).unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while !present(&ctx, "暂停预览") && Instant::now() < deadline {
        ctx.frame(&mut target, &mut app);
    }
    assert!(present(&ctx, "重复段") && present(&ctx, "连续播放"));
    click(&mut ctx, &mut target, &mut app, "尾段");
    ctx.frame(&mut target, &mut app);
    assert!(present(&ctx, "1/2") || present(&ctx, "2/2"));
    click(&mut ctx, &mut target, &mut app, "原始节奏");
    ctx.frame(&mut target, &mut app);
    assert!(present(&ctx, "暂停预览") && present(&ctx, "NPC 图鉴"));
    click(&mut ctx, &mut target, &mut app, "世界掉落");
    ctx.frame(&mut target, &mut app);
    assert!(!present(&ctx, "暂停预览"));
}

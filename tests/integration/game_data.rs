// SPDX-License-Identifier: GPL-3.0-only
use arad_forge::{
    core::{
        archive::{
            Source,
            classic::{ClassicPack, compiler::compile, tables::StringTable},
            crypto::CLASSIC_XOR_KEY,
        },
        game_data::{
            Awakening, Detail, Document, DropEdit, GameIndex, ShopFormat, ShopSlotChange,
            SkillContext, View,
        },
        text::TextEncoding,
    },
    service::WorkspaceSession,
};

pub(super) fn quest_fixture() -> Source {
    Source::Classic(ClassicPack::from_memory_files(b"Script/".to_vec(),1,CLASSIC_XOR_KEY,TextEncoding::UTF8,&[
        ("itemshop/test.shp",b"[sell item]\n101 102 -1 777\n"),
        ("quest/quest.lst",b"11 `first.qst`\n12 `next.qst`"),
        ("quest/first.qst",b"[name] `Start`\n[grade] `[epic]`\n[level] 5 20\n[type] `[seeking]`\n[int data] 101 102\n[reward type] `[item]`\n[reward int data] 0 101 102 1\n"),
        ("quest/next.qst",b"[name] `Next`\n[grade] `[daily]`\n[pre required quest] 11\n[monster reward item] 102 1 1 101 2 50 -1"),
        ("quest/extra.qst",b"[name] `Extra`\n[type] `[seeking]`\n[int data] 101 3 102"),
        ("stackable/stackable.lst",b"101 `silver.stk`\n102 `gold.stk`"),
        ("stackable/silver.stk",b"[name] `Silver`\n[rarity] 2"),
        ("stackable/gold.stk",b"[name] `Gold`\n[need material] 101 102"),
    ]))
}

#[test]
fn quest_graph_keeps_registries_separate_and_refreshes_both_directions() {
    let mut source = Source::Classic(ClassicPack::from_memory_files(
        b"test".to_vec(),
        1,
        CLASSIC_XOR_KEY,
        TextEncoding::UTF8,
        &[
            ("quest/quest.lst", b"1 `a.qst`\n2 `b.qst`"),
            ("n_quest/quest.lst", b"1 `c.qst`"),
            ("quest/a.qst", b"[name] `A`"),
            ("n_quest/c.qst", b"[name] `C`"),
            ("quest/b.qst", b"[pre required quest] 1 1 99"),
        ],
    ));
    let mut index = GameIndex::build(&source);
    let g = &index.quest_graph;
    assert_eq!(g["quest/a.qst"].next, [g["quest/b.qst"].entry]);
    assert_eq!(
        g["quest/b.qst"].previous,
        [(1, Some(g["quest/a.qst"].entry)), (99, None)]
    );
    assert!(g["n_quest/c.qst"].next.is_empty());
    source.replace_entry("quest/b.qst", b"[name] `B`").unwrap();
    assert!(index.refresh_entry(&source, "quest/b.qst"));
    assert!(index.quest_graph["quest/a.qst"].next.is_empty());
    assert!(index.quest_graph["quest/b.qst"].previous.is_empty());
}

#[test]
fn localized_quests_and_late_types_have_editable_fields_and_registry_links() {
    let path = "quest/early.qst";
    let text = "[이름] `Test`\n[등급] `에픽`\n[NPC 인덱스] 13\n[완료 NPC 인덱스] 12\n[레벨] 5 10\n\
        [선행 퀘스트] 123 [/선행 퀘스트]\n[타입] `구해오기`\n[정수 자료] 111 5 [/정수 자료]\n\
        [클리어 보상 아이템] 3 -1 222 6 100 7\n[보상 정수 자료] 333 8 0 500\n[보상 타입] `아이템`";
    let source = Source::Classic(ClassicPack::from_memory_files(
        b"test".to_vec(),
        1,
        CLASSIC_XOR_KEY,
        TextEncoding::UTF8,
        &[(path, text.as_bytes())],
    ));
    let index = GameIndex::build(&source);
    assert_eq!(index.quest_info[path].grade, 1);
    assert_eq!(index.quest_info[path].prerequisites, [123]);
    let doc = Document::load(&source, path, View::Quest).unwrap();
    let Detail::Quest(q) = &doc.detail else {
        panic!()
    };
    assert_eq!(
        q.items,
        [(111, "任务需求"), (222, "通关掉落"), (333, "任务奖励")]
    );
    assert!(!q.partial);
    let field = q.fields.iter().find(|f| f.label == "接取 NPC").unwrap();
    let mut session = WorkspaceSession::for_cli(source, false);
    session
        .apply_visual_fields(&doc, &[(field, "41")], None)
        .unwrap();
    assert_eq!(
        session
            .source_clone()
            .unwrap()
            .read()
            .unwrap()
            .read_file(path),
        text.replace("13", "41").as_bytes()
    );
}

#[test]
fn daily_stock_is_preview_only_and_purchase_logs_are_not_shops() {
    let path = "itemshop/event.shp";
    let source = Source::Classic(ClassicPack::from_memory_files(
        b"test".to_vec(), 1, CLASSIC_XOR_KEY, TextEncoding::UTF8, &[
            ("itemshop/log.shp", b"[log item]\n[npc] 1\n[item] 1 101\n[/log item]"),
            ("itemshop/empty.shp", b"[npc] 1\n[sell info]\n[use category] `default`\n[/sell info]"),
            ("itemshop/standalone.shp", b"[npc] 3\n[one a day start time] 1 2 3 4\n[/one a day start time]\n[one a day item] 101 102\n[/one a day item]"),
            ("itemshop/placeholder.shp", b"[npc] 4\n[sell item]\n[/sell item]\n[one a day start time] 1 2 3 4\n[/one a day start time]\n[one a day item] 103 104\n[/one a day item]"),
            ("itemshop/emptylist.shp", b"[sell info]\n[item list][/item list]\n[/sell info]\n[one a day start time] 1 2 3 4\n[/one a day start time]\n[one a day item] 103 104\n[/one a day item]"),
            (path, b"[npc] 2\n[sell info]\n[/sell info]\n[one a day start time] 1 2 3 4\n[/one a day start time]\n[one a day item] 101 -1\n[/one a day item]\n[one a day item] -1 102\n[/one a day item]"),
        ]));
    let index = GameIndex::build(&source);
    assert_eq!(index.shops.len(), 5);
    let empty = Document::load(&source, "itemshop/emptylist.shp", View::Shop).unwrap();
    assert!(
        matches!(empty.detail, Detail::Shop(s) if s.daily && s.tabs.len() == 1 && s.tabs[0].slots[0].0 == 103)
    );
    for format in [ShopFormat::Auto, ShopFormat::Fixed, ShopFormat::Tabbed] {
        let event = Document::load_with_shop_format(
            &source,
            "itemshop/placeholder.shp",
            View::Shop,
            format,
        )
        .unwrap();
        assert!(!event.editable);
        assert!(matches!(event.detail, Detail::Shop(s) if s.daily && s.tabs[0].slots[0].0 == 103));
    }
    let standalone = Document::load(&source, "itemshop/standalone.shp", View::Shop).unwrap();
    assert!(!standalone.editable);
    assert!(matches!(standalone.detail, Detail::Shop(s) if s.daily && s.tabs[0].slots.len() == 2));
    assert!(
        !Document::load(&source, "itemshop/empty.shp", View::Shop)
            .unwrap()
            .editable
    );
    let doc = Document::load(&source, path, View::Shop).unwrap();
    assert!(!doc.editable);
    let Detail::Shop(shop) = &doc.detail else {
        panic!()
    };
    assert!(shop.daily && shop.tabs.iter().all(|t| !t.can_append()));
    assert_eq!(shop.tabs[0].slots[0].0, 101);
    assert_eq!(shop.tabs[1].slots[1].0, 102);
    let mut session = WorkspaceSession::new_ephemeral();
    session.load_source_sync(source);
    assert!(
        session
            .apply_visual_fields(&doc, &[(&shop.tabs[0].slots[0].1, "103")], None)
            .is_err()
    );
    assert_eq!(session.history.cursor, 0);
}

#[test]
fn quest_fields_identify_roles_and_preserve_other_operands() {
    let mut session = WorkspaceSession::new_ephemeral();
    session.load_source_sync(quest_fixture());
    let source = session.source_clone().unwrap();
    let path = "quest/first.qst";
    let index = GameIndex::build(&source.read().unwrap());
    assert_eq!(index.quests.len(), 3);
    assert_eq!(index.quests[0].id, Some(11));
    assert_eq!(index.quests[2].id, None);
    assert_eq!(index.quest_info[path].grade, 1);
    assert_eq!(index.quest_info["quest/next.qst"].prerequisites, [11]);
    let doc = Document::load(&source.read().unwrap(), path, View::Quest).unwrap();
    let Detail::Quest(q) = &doc.detail else {
        panic!()
    };
    assert_eq!(q.items, [(101, "任务需求"), (102, "任务奖励")]);
    let Detail::Quest(bad) =
        Document::load(&source.read().unwrap(), "quest/extra.qst", View::Quest)
            .unwrap()
            .detail
    else {
        panic!()
    };
    assert!(bad.partial && bad.items.is_empty() && bad.fields.is_empty());
    let original = source.read().unwrap().read_file(path);
    assert!(
        session
            .apply_visual_fields(&doc, &[(&q.fields[0], "21")], None)
            .is_err()
    );
    session
        .apply_visual_fields(&doc, &[(&q.fields[0], "6"), (&q.fields[3], "30")], None)
        .unwrap();
    let after = String::from_utf8(source.read().unwrap().read_file(path)).unwrap();
    assert_eq!(
        after,
        String::from_utf8(original.clone())
            .unwrap()
            .replace("5 20", "6 20")
            .replace("101 102\n", "101 30\n")
    );
    session.checkout_history(0).unwrap();
    assert_eq!(source.read().unwrap().read_file(path), original);
}

#[test]
fn batch_shelf_changes_are_atomic_in_both_layouts() {
    for (pack, path, expected) in [
        (quest_fixture(), "itemshop/test.shp", vec![-1, -1, -1, 777]),
        (fixture(), "itemshop/market.shp", vec![]),
    ] {
        let mut session = WorkspaceSession::new_ephemeral();
        session.load_source_sync(pack);
        let source = session.source_clone().unwrap();
        let original = source.read().unwrap().read_file(path);
        let read = || Document::load(&source.read().unwrap(), path, View::Shop).unwrap();
        let ids = || {
            let Detail::Shop(s) = read().detail else {
                panic!()
            };
            s.tabs[0].slots.iter().map(|s| s.0).collect::<Vec<_>>()
        };
        assert!(
            session
                .apply_visual_fields(
                    &read(),
                    &[],
                    Some(ShopSlotChange::RemoveMany {
                        tab: 0,
                        indices: vec![0, 0]
                    })
                )
                .is_err()
        );
        session
            .apply_visual_fields(
                &read(),
                &[],
                Some(ShopSlotChange::RemoveMany {
                    tab: 0,
                    indices: vec![0, 1],
                }),
            )
            .unwrap();
        assert_eq!(ids(), expected);
        session
            .apply_visual_fields(
                &read(),
                &[],
                Some(ShopSlotChange::Append {
                    tab: 0,
                    items: vec![101, 102],
                }),
            )
            .unwrap();
        assert!(ids().ends_with(&[101, 102]));
        assert_eq!(session.history.cursor, 2);
        session.checkout_history(1).unwrap();
        assert_eq!(ids(), expected);
        session.checkout_history(0).unwrap();
        assert_eq!(source.read().unwrap().read_file(path), original);
    }
}

pub(super) fn fixture() -> Source {
    let mut table = StringTable::new(TextEncoding::UTF8);
    let mut entries = Vec::new();
    for (path, script) in [
        (
            "itemshop/itemshop.lst",
            "1\t`market.shp`\n2\t`supplies.shp`\n3\t`legacy.shp`\n",
        ),
        (
            "itemshop/market.shp",
            "[NPC]\n7\n[sell info]\n[tab]\n`装备`\n[item list]\n101\t102\n[/item list]\n[/tab]\n[tab]\n`空页`\n[item list]\n[/item list]\n[/tab]\n[tab]\n`装备`\n[item list]\n900\n[/item list]\n[/tab]\n[/sell info]\n",
        ),
        (
            "itemshop/supplies.shp",
            "[NPC]\n8\n[sell info]\n[item list]\n900\n[/item list]\n[tab]\n`分类货架`\n[category entry]\n[id]\n5\n[item list]\n101\n[/item list]\n[/category entry]\n[category entry]\n[id]\n6\n[item list]\n102\n[/item list]\n[/category entry]\n[/tab]\n[/sell info]\n",
        ),
        (
            "itemshop/legacy.shp",
            "[NPC]\n8\n[type]\n`[etc shop]`\n[sell item]\n101\t-1\t102\n",
        ),
        ("npc/npc.lst", "7\t`trainer.npc`\n8\t`supplier.npc`\n"),
        (
            "npc/trainer.npc",
            "[name]\n`导师`\n[skill]\n`[fighter]`\n4\n[/skill]\n",
        ),
        (
            "npc/supplier.npc",
            "[name]\n`杂货商`\n[big face]\n`Item/visual-test.img`\t0\n",
        ),
        (
            "equipment/equipment.lst",
            "101\t`character/weapon/sword.equ`\n102\t`character/weapon/blade.equ`\n",
        ),
        (
            "equipment/character/weapon/sword.equ",
            "[name]\n`Sword`\n[icon]\n`Item/visual-test.img`\n0\n",
        ),
        ("equipment/character/weapon/blade.equ", "[name]\n`Blade`\n"),
        ("stackable/stackable.lst", "900\t`pot.stk`\n"),
        (
            "stackable/pot.stk",
            "[name]\n`Pot`\n[icon]\n`Item/visual-test.img`\t0\n[stackable type]\n`[legacy]`\n1\n[int data]\n101\n102\t70000\n[/int data]\n",
        ),
        (
            "stackable/healing_potion.stk",
            "[name]\n`Healing potion`\n[icon]\n`Item/visual-test.img`\t0\n[stackable type]\n`[consume]`\n",
        ),
        (
            "etc/worlddrop.etc",
            "[world drop]\n1\t2400\t101\t800\t-1\t4\t3000\t102\t100\t900\t100\t-1\n[/world drop]\n",
        ),
        (
            "etc/worlddropnetcafe.etc",
            "[world drop]\n4\t1000\t900\t600\t-1\n[/world drop]\n",
        ),
        (
            "skill/fighterskill.lst",
            "4\t`fighter/kick.skl`\n5\t`fighter/combo.skl`\n6\t`fighter/awake.skl`\n7\t`fighter/awake2.skl`\n",
        ),
        ("character/character.lst", "1\t`fighter/fighter.chr`\n"),
        (
            "character/fighter/fighter.chr",
            "[growtype name]\n`Fighter`\t`鬥氣師`\t`武鬥`\n[growtype 1]\n[growtype 2]\n[growtype 3]\n[awakening name]\n`Champion`\t`Kaiser`\n[awakening 1]\n[awakening skill]\n6\t1\n[/awakening skill]\n[awakening 2]\n",
        ),
        (
            "skill/fighter/awake.skl",
            "[name]\n`觉醒技`\n[required level]\n50\n[required level range]\n5\n[maximum level]\n8\n[growtype maximum level]\n0\t0\t0\n[second growtype maximum level]\n0\t0\t0\t0\t4\t8\n[skill fitness growtype]\n[/skill fitness growtype]\n[skill fitness second growtype]\n1\t2\n[/skill fitness second growtype]\n[purchase cost]\n45\t60\n",
        ),
        (
            "skill/fighter/awake2.skl",
            "[name]\n`二觉技`\n[required level]\n85\n[required level range]\n5\n[maximum level]\n8\n[growtype maximum level]\n0\t0\t0\n[second growtype maximum level]\n0\t0\t0\t0\t0\t8\n[skill fitness second growtype]\n2\n[/skill fitness second growtype]\n",
        ),
        (
            "skill/fighter/kick.skl",
            "[name]\n`踢击`\n[icon]\n`Item/visual-test.img`\t0\n[required level]\n5\n[required level range]\n2\n[maximum level]\n4\n[level info]\n1.5\t12\n[/level info]\n[dungeon]\n[cool time]\n1000\t2000\n[consume MP]\n5\t30\n[level info]\n2\t10\t20\t30\t40\n[/level info]\n[/dungeon]\n[pvp]\n[cool time]\n3000\t4000\n[level info]\n2\t11\t21\t31\t41\n[/level info]\n[/pvp]\n",
        ),
        (
            "skill/fighter/combo.skl",
            "[name]\n`连击`\n[required level]\n9\n[required level range]\n3\n[maximum level]\n3\n[pre required skill]\n4\t2\n",
        ),
        (
            "clientonly/skilltree/fighter_sp.co",
            "[character job]\n`[fighter]`\n`striker`\n[skill info]\n[index]\n4\n[cell pos]\n1\t2\n[/skill info]\n[skill info]\n[index]\n5\n[cell pos]\n2\t3\n[/skill info]\n[/character job]\n",
        ),
        (
            "clientonly/skilltree/fighter_tp.co",
            "[character job]\n`[fighter]`\n`striker`\n[skill info]\n[index]\n4\n[icon pos]\n47\t94\n[/skill info]\n[/character job]\n",
        ),
    ] {
        entries.push((
            path,
            compile(&mut table, &format!("#PVF_File\n{script}")).unwrap(),
        ));
    }
    entries.push(("stringtable.bin", table.create_string_table()));
    let refs: Vec<_> = entries.iter().map(|(p, b)| (*p, b.as_slice())).collect();
    Source::Classic(ClassicPack::from_memory_files(
        b"test-game-data".to_vec(),
        1,
        CLASSIC_XOR_KEY,
        TextEncoding::UTF8,
        &refs,
    ))
}

#[test]
fn world_drop_edits_keep_duplicate_levels_and_archive_history_exact() {
    let mut session = WorkspaceSession::new_ephemeral();
    session.load_source_sync(fixture());
    let source = session.source_clone().unwrap();
    let path = "etc/worlddropnetcafe.etc";
    let read = || Document::load(&source.read().unwrap(), path, View::Drops).unwrap();
    let bytes = || source.read().unwrap().read_file(path);
    let original = bytes();
    let stale = read();
    let edits = [
        DropEdit::InsertBand {
            first: true,
            level: 4,
            gate: 9,
        },
        DropEdit::SetItem {
            band: 0,
            item: None,
            id: 900,
            weight: i32::MAX,
        },
        DropEdit::SetItem {
            band: 0,
            item: None,
            id: 900,
            weight: i32::MAX,
        },
        DropEdit::SetItem {
            band: 0,
            item: Some(1),
            id: 101,
            weight: i32::MAX - 1,
        },
        DropEdit::UpdateBand {
            band: 0,
            level: 4,
            gate: 10,
        },
    ];
    for edit in edits {
        session.apply_drop_edit(&read(), edit).unwrap();
    }
    let Detail::Drops(table) = read().detail else {
        panic!("drop table")
    };
    assert_eq!(table.bands[0].items, [(900, i32::MAX), (101, i32::MAX - 1)]);
    assert_eq!(table.bands[0].total_weight, 2 * i64::from(i32::MAX) - 1);
    assert_eq!((table.bands[0].level, table.bands[0].gate), (4, 10));
    assert_eq!((table.bands[1].level, table.bands[1].gate), (4, 1000));
    assert!(
        session
            .apply_drop_edit(&stale, DropEdit::RemoveBand { band: 0 })
            .is_err()
    );
    assert!(
        session
            .apply_drop_edit(
                &read(),
                DropEdit::SetItem {
                    band: 0,
                    item: None,
                    id: 0,
                    weight: 13
                },
            )
            .is_err()
    );
    assert_eq!(session.history.cursor, edits.len());
    let edited = bytes();
    session
        .apply_drop_edit(&read(), DropEdit::RemoveItem { band: 0, item: 1 })
        .unwrap();
    session
        .apply_drop_edit(&read(), DropEdit::RemoveBand { band: 0 })
        .unwrap();
    assert_eq!(bytes(), original);
    session.checkout_history(edits.len()).unwrap();
    assert_eq!(bytes(), edited);
    session.checkout_history(0).unwrap();
    assert_eq!(bytes(), original);
}

#[test]
fn world_drop_text_edits_keep_comments_and_reject_an_incomplete_tail() {
    let path = "etc/worlddrop.etc";
    let script = b"\xef\xbb\xbf#PVF_File\r\n[world drop]\r\n1 10 101 // keep comment\r\n20 -1\r\n2 40 -1\r\n3 60 900\r\n[/world drop]\r\n[other]\r\n4\r\n";
    let mut session = WorkspaceSession::new_ephemeral();
    session.load_source_sync(Source::Classic(ClassicPack::from_memory_files(
        b"test-world-drop".to_vec(),
        1,
        CLASSIC_XOR_KEY,
        TextEncoding::UTF8,
        &[(path, script)],
    )));
    let source = session.source_clone().unwrap();
    let read = || Document::load(&source.read().unwrap(), path, View::Drops).unwrap();
    let Detail::Drops(table) = read().detail else {
        panic!("drop table")
    };
    assert_eq!(table.skipped_records, 1);
    assert!(!table.can_append());
    assert!(
        session
            .apply_drop_edit(
                &read(),
                DropEdit::InsertBand {
                    first: false,
                    level: 4,
                    gate: 0
                }
            )
            .is_err()
    );
    session
        .apply_drop_edit(
            &read(),
            DropEdit::InsertBand {
                first: true,
                level: 4,
                gate: 0,
            },
        )
        .unwrap();
    session
        .apply_drop_edit(
            &read(),
            DropEdit::SetItem {
                band: 0,
                item: None,
                id: 102,
                weight: 0,
            },
        )
        .unwrap();
    session
        .apply_drop_edit(&read(), DropEdit::RemoveBand { band: 1 })
        .unwrap();
    let Detail::Drops(table) = read().detail else {
        panic!("drop table")
    };
    assert_eq!(
        table.bands.iter().map(|b| b.level).collect::<Vec<_>>(),
        [4, 2]
    );
    assert_eq!(table.bands[0].items, [(102, 0)]);
    assert_eq!(table.skipped_records, 1);
    let raw = source.read().unwrap().read_file(path);
    assert!(raw.starts_with(b"\xef\xbb\xbf"));
    let text = String::from_utf8(raw).unwrap();
    assert!(text.contains("// keep comment\r\n"));
    assert!(text.ends_with("2 40 -1\r\n3 60 900\r\n[/world drop]\r\n[other]\r\n4\r\n"));
    assert!(!text.replace("\r\n", "").contains('\n'));
}

#[test]
fn world_drop_text_insertion_preserves_inline_comments_and_local_line_endings() {
    let path = "etc/worlddrop.etc";
    let script = b"#PVF_File\r\n[world drop] // opening\r\n1 10 -1\r\n[/world drop]\r\n[world drop]\r2 20 -1 // existing band\r[/world drop]\r";
    let mut session = WorkspaceSession::new_ephemeral();
    session.load_source_sync(Source::Classic(ClassicPack::from_memory_files(
        b"test-world-drop".to_vec(),
        1,
        CLASSIC_XOR_KEY,
        TextEncoding::UTF8,
        &[(path, script)],
    )));
    let source = session.source_clone().unwrap();
    let read = || Document::load(&source.read().unwrap(), path, View::Drops).unwrap();
    for (first, level) in [(true, 3), (false, 4)] {
        session
            .apply_drop_edit(
                &read(),
                DropEdit::InsertBand {
                    first,
                    level,
                    gate: 0,
                },
            )
            .unwrap();
    }
    let bytes = source.read().unwrap().read_file(path);
    assert_eq!(
        bytes,
        b"#PVF_File\r\n[world drop] // opening\r\n3\t0\t-1\r\n1 10 -1\r\n[/world drop]\r\n[world drop]\r2 20 -1 // existing band\r4\t0\t-1\r[/world drop]\r"
    );
    let Detail::Drops(table) = read().detail else {
        panic!("drop table")
    };
    assert_eq!(
        table
            .bands
            .iter()
            .map(|band| band.level)
            .collect::<Vec<_>>(),
        [3, 1, 2, 4],
    );
}

#[test]
fn visual_catalog_resolves_ids_and_keeps_dialects_distinct() {
    let source = fixture();
    let index = GameIndex::build(&source);
    assert_eq!(
        index.item(102).unwrap().path,
        "equipment/character/weapon/blade.equ"
    );
    assert_eq!(index.trainers["fighter"][&4], ["npc/trainer.npc"]);
    assert_eq!(index.shops.len(), 3);
    assert_eq!(index.npc_info[&8].name, "杂货商");
    assert_eq!(index.npc_info[&8].portraits[0].frame, 0);
    assert_eq!(index.shop_info["itemshop/supplies.shp"].goods, 3);
    let shop = Document::load(&source, "itemshop/supplies.shp", View::Shop).unwrap();
    let Detail::Shop(shop) = shop.detail else {
        panic!("shop")
    };
    assert_eq!(
        shop.tabs
            .iter()
            .map(|tab| (tab.category, tab.slots[0].0))
            .collect::<Vec<_>>(),
        [(None, 900), (Some(5), 101), (Some(6), 102)]
    );
    let doc = Document::load(&source, &index.drops[0], View::Drops).unwrap();
    let Detail::Drops(table) = doc.detail else {
        panic!("drop table")
    };
    let bands = table.bands;
    assert_eq!(
        bands.iter().map(|band| band.level).collect::<Vec<_>>(),
        [1, 4]
    );
    assert_eq!(bands[1].items, [(102, 100), (900, 100)]);
    assert_eq!(bands[1].total_weight, 200);
    let doc = Document::load(&source, &index.item(900).unwrap().path, View::Item).unwrap();
    let Detail::Item(item) = doc.detail else {
        panic!("item card")
    };
    let pool = item.prize_pool.unwrap();
    assert_eq!(pool.fallback, Some((101, 1)));
    assert_eq!(pool.prizes, [(102, 70000, 1)]);
    for (path, expected) in index.skills[0]
        .trees
        .iter()
        .zip([(1, 2, false), (47, 94, true)])
    {
        let doc = Document::load(&source, path, View::Tree).unwrap();
        let Detail::Tree(t) = doc.detail else {
            panic!("tree")
        };
        let node = &t.variants[0].nodes[0];
        assert_eq!((node.x, node.y, node.pixels), expected);
    }
}

#[test]
fn visual_edits_preserve_other_tokens_and_undo_exactly() {
    let mut session = WorkspaceSession::new_ephemeral();
    session.load_source_sync(fixture());
    let source = session.source_clone().unwrap();
    let path = "skill/fighter/kick.skl";
    let (doc, before) = {
        let guard = source.read().unwrap();
        (
            Document::load(&guard, path, View::Skill).unwrap(),
            guard.read_file(path),
        )
    };
    let Detail::Skill(skill) = &doc.detail else {
        panic!("skill form")
    };
    let field = &skill.groups[0].1[0];
    let (dungeon_index, (_, dungeon)) = skill
        .groups
        .iter()
        .enumerate()
        .find(|(_, (label, _))| label == "地下城 · 逐级参数")
        .unwrap();
    assert_eq!(skill.level_columns[&dungeon_index], 2);
    assert_eq!(
        dungeon.iter().map(|f| f.value.as_str()).collect::<Vec<_>>(),
        ["10", "20", "30", "40"]
    );
    assert_eq!(skill.level_row(dungeon_index, 2).unwrap()[0].value, "30");
    assert!(skill.level_row(dungeon_index, 3).is_none());
    assert!(matches!(
        session.apply_visual_fields(&doc, &[(field, "6"), (field, "7")], None),
        Err(message) if message.contains("重叠")
    ));
    assert_eq!(session.history.cursor, 0);
    assert_eq!(source.read().unwrap().read_file(path), before);
    session.set_fixed_encoding(TextEncoding::CN);
    assert!(matches!(
        session.apply_visual_fields(&doc, &[(field, "8")], None),
        Err(message) if message.contains("编码已切换")
    ));
    assert_eq!(session.history.cursor, 0);
    assert_eq!(source.read().unwrap().read_file(path), before);
    session.set_fixed_encoding(TextEncoding::UTF8);
    assert!(
        session
            .apply_visual_fields(&doc, &[(field, "-1")], None)
            .is_err()
    );
    session
        .apply_visual_fields(&doc, &[(field, "8")], None)
        .unwrap();
    let after = source.read().unwrap().read_file(path);
    assert_eq!(before.len(), after.len());
    assert_eq!(before.iter().zip(&after).filter(|(a, b)| a != b).count(), 1);
    assert!(
        session
            .apply_visual_fields(&doc, &[(field, "9")], None)
            .is_err()
    );
    session.checkout_history(0).unwrap();
    assert_eq!(source.read().unwrap().read_file(path), before);
    session.checkout_history(1).unwrap();
    assert_eq!(source.read().unwrap().read_file(path), after);

    let doc = Document::load(&source.read().unwrap(), path, View::Skill).unwrap();
    let Detail::Skill(skill) = &doc.detail else {
        panic!("skill")
    };
    session
        .apply_visual_fields(&doc, &[(&skill.groups[dungeon_index].1[2], "45")], None)
        .unwrap();
    let doc = Document::load(&source.read().unwrap(), path, View::Skill).unwrap();
    let Detail::Skill(skill) = doc.detail else {
        panic!("skill")
    };
    assert_eq!(skill.groups[dungeon_index].1[2].value, "45");
    let pvp = skill
        .groups
        .iter()
        .find(|(label, _)| label == "决斗场 · 逐级参数")
        .unwrap();
    assert_eq!(pvp.1[2].value, "31");

    let path = "itemshop/market.shp";
    let doc = Document::load(&source.read().unwrap(), path, View::Shop).unwrap();
    session
        .apply_visual_fields(
            &doc,
            &[],
            Some(ShopSlotChange::Place {
                tab: 1,
                index: 0,
                item_id: 900,
            }),
        )
        .unwrap();
    let doc = Document::load(&source.read().unwrap(), path, View::Shop).unwrap();
    let Detail::Shop(shop) = &doc.detail else {
        panic!("shop form")
    };
    assert_eq!(shop.tabs[0].slots.len(), 2);
    assert_eq!(shop.tabs[1].slots[0].0, 900);
}

#[test]
fn visual_index_refreshes_summaries_in_place_after_an_edit_and_undo() {
    let mut session = WorkspaceSession::new_ephemeral();
    session.load_source_sync(fixture());
    let source = session.source_clone().unwrap();
    let shop_path = "itemshop/supplies.shp";
    let skill_path = "skill/fighter/kick.skl";
    let (mut index, shop, skill) = {
        let source = source.read().unwrap();
        (
            GameIndex::build(&source),
            Document::load(&source, shop_path, View::Shop).unwrap(),
            Document::load(&source, skill_path, View::Skill).unwrap(),
        )
    };
    let Detail::Skill(fields) = &skill.detail else {
        panic!("skill")
    };
    session
        .apply_visual_fields(&skill, &[(&fields.groups[0].1[0], "8")], None)
        .unwrap();
    session
        .apply_visual_fields(
            &shop,
            &[],
            Some(ShopSlotChange::Remove { tab: 0, index: 0 }),
        )
        .unwrap();
    let refresh = |index: &mut GameIndex| {
        let source = source.read().unwrap();
        assert!(index.refresh_entry(&source, skill_path));
        assert!(index.refresh_entry(&source, shop_path));
        assert!(!index.refresh_entry(&source, "skill/fighterskill.lst"));
    };
    refresh(&mut index);
    assert_eq!(index.shop_info[shop_path].goods, 2);
    assert_eq!(index.skill_info[skill_path].learning.first, Some(8));
    session.checkout_history(0).unwrap();
    refresh(&mut index);
    assert_eq!(index.shop_info[shop_path].goods, 3);
    assert_eq!(index.skill_info[skill_path].learning.first, Some(5));
}

#[test]
fn visual_text_only_offers_complete_supported_numbers() {
    let source = Source::Classic(ClassicPack::from_memory_files(
        b"test-game-data".to_vec(),
        1,
        CLASSIC_XOR_KEY,
        TextEncoding::UTF8,
        &[(
            "skill/test.skl",
            b"#PVF_File\n[static data]\n2147483648\t.13\t14.\t1e-7\t1.5\t+8\t-12// numeric data\n[/static data]\n",
        )],
    ));
    let document = Document::load(&source, "skill/test.skl", View::Skill).unwrap();
    let Detail::Skill(skill) = document.detail else {
        panic!("skill")
    };
    let (_, fields) = &skill.groups[0];
    assert_eq!(
        fields
            .iter()
            .map(|field| field.value.as_str())
            .collect::<Vec<_>>(),
        ["1.5", "8", "-12"]
    );
}

#[test]
fn shop_move_extends_a_fixed_shelf_and_undo_restores_the_original_slots() {
    let mut session = WorkspaceSession::new_ephemeral();
    session.load_source_sync(fixture());
    let source = session.source_clone().unwrap();
    let path = "itemshop/legacy.shp";
    let document = Document::load(&source.read().unwrap(), path, View::Shop).unwrap();
    let Detail::Shop(shop) = &document.detail else {
        panic!("shop")
    };
    assert_eq!(shop.tabs[0].slots[1].0, -1);
    let original = source.read().unwrap().read_file(path);
    session
        .apply_visual_fields(
            &document,
            &[(&shop.tabs[0].slots[0].1, "-1")],
            Some(ShopSlotChange::Place {
                tab: 0,
                index: 7,
                item_id: 101,
            }),
        )
        .unwrap();
    let updated = Document::load(&source.read().unwrap(), path, View::Shop).unwrap();
    let Detail::Shop(shop) = updated.detail else {
        panic!("shop")
    };
    assert_eq!(
        shop.tabs[0]
            .slots
            .iter()
            .map(|(id, _)| *id)
            .collect::<Vec<_>>(),
        [-1, -1, 102, -1, -1, -1, -1, 101]
    );
    session.checkout_history(0).unwrap();
    assert_eq!(source.read().unwrap().read_file(path), original);
}

#[test]
fn skill_detail_preserves_long_descriptions_and_falls_back_on_missing_links() {
    let long = "详细说明".repeat(180);
    let full = format!("[name] `Skill`\n[explain] `{long}` `最后一段`\n[basic explain] `摘要`\n");
    let fallback = "[name] `Skill`\n[explain] `<12::missing>`\n[basic explain] `第一行\\n第二行`\n";
    let source = Source::Classic(ClassicPack::from_memory_files(
        b"test".to_vec(),
        1,
        CLASSIC_XOR_KEY,
        TextEncoding::UTF8,
        &[
            ("skill/full.skl", full.as_bytes()),
            ("skill/fallback.skl", fallback.as_bytes()),
        ],
    ));
    for (path, expected) in [
        ("skill/full.skl", format!("{long}\n最后一段")),
        ("skill/fallback.skl", "第一行\n第二行".to_owned()),
    ] {
        let Detail::Skill(skill) = Document::load(&source, path, View::Skill).unwrap().detail
        else {
            panic!("expected skill")
        };
        assert_eq!(skill.description, expected);
    }
}

#[test]
fn skill_learning_distinguishes_character_level_from_prerequisite_rank() {
    let index = GameIndex::build(&fixture());
    let kick = &index.skill_info["skill/fighter/kick.skl"].learning;
    let combo = &index.skill_info["skill/fighter/combo.skl"].learning;
    assert_eq!(combo.prerequisite, [(4, 2)]);
    let kick = kick.limits(SkillContext::default());
    let combo = combo.limits(SkillContext::default());
    assert_eq!(kick.level_for_rank(2), Some(7));
    assert_eq!(kick.rank_starting_at(7), Some(2));
    assert_eq!(kick.level_for_rank(5), None);
    assert_eq!(kick.rank_starting_at(13), None);
    assert_eq!(combo.rank_starting_at(9), Some(1));
}

#[test]
fn skill_learning_keeps_regular_caps_and_first_known_threshold() {
    use arad_forge::core::game_data::SkillLearning;

    let skill = SkillLearning {
        first: Some(5),
        maximum: Some(4),
        growtype_caps: Some(vec![0, 8, 0]),
        awakening_caps: Some(vec![0, 0, 3, 10, 6, 0]),
        awakening_fitness: Some(vec![0, 1, 2, 3, 4, 5]),
        sp: vec![10, 20],
        tp: vec![0, 2],
        ..SkillLearning::default()
    };
    let limits = |job, stage| {
        skill.limits(SkillContext {
            growtype: Some(job),
            awakening: stage,
        })
    };
    assert_eq!(skill.storage_cap(), Some(8));
    assert_eq!(limits(1, Awakening::None).cap, Some(8));
    assert_eq!(limits(1, Awakening::First).cap, Some(8));
    assert_eq!(limits(1, Awakening::Second).cap, Some(10));
    assert_eq!(limits(2, Awakening::First).cap, Some(6));
    assert_eq!(limits(2, Awakening::Second).cap, Some(0));
    let preview = limits(1, Awakening::None);
    assert_eq!(preview.rank_at_level(4), Some(0));
    assert_eq!(preview.rank_at_level(5), Some(1));
    assert_eq!(preview.rank_at_level(20), Some(1));
    assert_eq!(preview.level_for_rank(2), None);
    assert_eq!(skill.learning_cost(3), Some((20, 2)));
}

#[test]
fn skill_branch_uses_character_slots_and_awakenings_for_limits() {
    let source = fixture();
    let index = GameIndex::build(&source);
    let group = &index.skills[0];
    let Detail::Tree(tree) = Document::load(&source, &group.trees[0], View::Tree)
        .unwrap()
        .detail
    else {
        panic!("skill tree");
    };
    assert_eq!(group.branch_slot(&tree.variants[0]), Some(2));
    let striker = group.growtype(2).unwrap();
    assert_eq!(striker.awakening_name(Awakening::Second), Some("Kaiser"));
    assert_eq!(striker.granted_rank(Awakening::Second, 6), Some(1));
    assert!(!group.growtype(1).unwrap().supports(Awakening::First));
    let skill = &index.skill_info["skill/fighter/awake.skl"].learning;
    let limits = |job, awakening| {
        skill.limits(SkillContext {
            growtype: Some(job),
            awakening,
        })
    };
    assert_eq!(skill.growtype_fitness.as_deref(), Some([].as_slice()));
    assert_eq!(skill.awakening_fitness.as_deref(), Some([1, 2].as_slice()));
    assert_eq!(skill.learning_cost(3), Some((60, 0)));
    assert_eq!(limits(1, Awakening::Second).cap, Some(0));
    assert_eq!(limits(2, Awakening::None).next_rank(50), None);
    assert_eq!(limits(2, Awakening::First).rank_at_level(90), Some(4));
    assert_eq!(limits(2, Awakening::Second).rank_at_level(70), Some(5));
    assert_eq!(limits(2, Awakening::Second).next_rank(70), Some((6, 75)));
    assert_eq!(
        limits(2, Awakening::First).next_rank_after(49, 1),
        Some((2, 55))
    );
    assert_eq!(skill.limits(SkillContext::default()).cap, None);
    let second = &index.skill_info["skill/fighter/awake2.skl"].learning;
    assert_eq!(
        second
            .limits(SkillContext {
                growtype: Some(2),
                awakening: Awakening::First
            })
            .cap,
        Some(0)
    );
    assert_eq!(
        second
            .limits(SkillContext {
                growtype: Some(2),
                awakening: Awakening::Second
            })
            .rank_starting_at(85),
        Some(1)
    );
}

#[test]
fn empty_skill_tree_entries_keep_the_legacy_skill_list_available() {
    let Source::Classic(mut pack) = fixture() else {
        unreachable!()
    };
    for kind in ["sp", "tp"] {
        assert!(pack.write_file_by_path(&format!("clientonly/skilltree/fighter_{kind}.co"), &[]));
    }
    let index = GameIndex::build(&Source::Classic(pack));
    let fighter = &index.skills[0];
    assert!(fighter.trees.is_empty());
    assert_eq!(fighter.skills.len(), 4);
}

#[test]
fn legacy_localized_job_names_do_not_enable_placeholder_second_awakenings() {
    let names = "job>格斗家\nstriker>散打\nfirst>武神\nplaceholder>占位名称\n";
    let source = Source::Classic(ClassicPack::from_memory_files(
        b"test-legacy-skill".to_vec(),
        1,
        CLASSIC_XOR_KEY,
        TextEncoding::UTF8,
        &[
            ("n_string.lst", b"0\t`job.str`\n"),
            ("job.str", names.as_bytes()),
            ("character/character.lst", b"1\t`fighter/fighter.chr`\n"),
            ("character/fighter/fighter.chr", b"[growtype name]\n<0::job> <0::striker>\n[growtype 2]\n[awakening name]\n<0::first> <0::placeholder>\n[awakening 1]\n[awakening skill]\n4 1\n[/awakening skill]\n[awakening 2]\n[awakening skill]\n[/awakening skill]\n"),
            ("skill/fighterskill.lst", b"4\t`fighter/passive.skl`\n"),
            ("skill/fighter/passive.skl", b"[required level]\n48\n[growtype maximum level]\n0 0\n[second growtype maximum level]\n0 0 10 0\n"),
        ],
    ));
    let index = GameIndex::build(&source);
    let job = index.skills[0].growtype(1).unwrap();
    assert_eq!(job.name, "散打");
    assert_eq!(job.awakening_name(Awakening::First), Some("武神"));
    assert_eq!(job.granted_rank(Awakening::First, 4), Some(1));
    assert!(!job.supports(Awakening::Second));
}

#[test]
fn shop_can_retry_with_a_different_script_format() {
    let source = fixture();
    for (path, actual, wrong) in [
        ("itemshop/market.shp", ShopFormat::Tabbed, ShopFormat::Fixed),
        ("itemshop/legacy.shp", ShopFormat::Fixed, ShopFormat::Tabbed),
    ] {
        assert!(Document::load_with_shop_format(&source, path, View::Shop, wrong).is_err());
        for selection in [actual, ShopFormat::Auto] {
            let Detail::Shop(shop) =
                Document::load_with_shop_format(&source, path, View::Shop, selection)
                    .unwrap()
                    .detail
            else {
                panic!("shop");
            };
            assert_eq!(shop.format, actual);
        }
    }
}

#[test]
fn shop_recovers_repeated_list_terminators_and_nested_categories() {
    let scripts = [
        (
            "itemshop/repeated.shp",
            "[sell info]\n[item list]\n101\t-1\t102\n[item list]\n[/sell info]\n",
        ),
        (
            "itemshop/empty.shp",
            "[sell info]\n[item list]\n[item list]\n[/sell info]\n",
        ),
        (
            "itemshop/nested.shp",
            concat!(
                "[sell info]\n[tab]\n`首饰`\n[category entry]\n[id]\n51\n",
                "[item list]\n101\n[/item list]\n[category entry]\n[id]\n52\n",
                "[item list]\n102\n[/item list]\n[/category entry]\n[/category entry]\n",
                "[/tab]\n[/sell info]\n",
            ),
        ),
        (
            "itemshop/ambiguous.shp",
            "[sell info]\n[item list]\n101\n[item list]\n102\n[/sell info]\n",
        ),
    ];
    let mut table = StringTable::new(TextEncoding::UTF8);
    let mut entries: Vec<_> = scripts
        .into_iter()
        .map(|(path, script)| {
            (
                path,
                compile(&mut table, &format!("#PVF_File\n{script}")).unwrap(),
            )
        })
        .collect();
    entries.push(("stringtable.bin", table.create_string_table()));
    let refs: Vec<_> = entries
        .iter()
        .map(|(path, bytes)| (*path, bytes.as_slice()))
        .collect();
    let source = Source::Classic(ClassicPack::from_memory_files(
        b"test-shops".to_vec(),
        1,
        CLASSIC_XOR_KEY,
        TextEncoding::UTF8,
        &refs,
    ));
    let read = |source: &Source, path: &str| {
        let doc = Document::load(source, path, View::Shop).unwrap();
        let Detail::Shop(shop) = &doc.detail else {
            panic!("shop")
        };
        let shop = shop.clone();
        (doc, shop)
    };
    let (_, repeated) = read(&source, "itemshop/repeated.shp");
    assert_eq!(repeated.tabs.len(), 1);
    assert_eq!(
        repeated.tabs[0]
            .slots
            .iter()
            .map(|slot| slot.0)
            .collect::<Vec<_>>(),
        [101, -1, 102]
    );
    let (empty, empty_shop) = read(&source, "itemshop/empty.shp");
    assert_eq!(empty_shop.tabs.len(), 1);
    assert!(empty_shop.tabs[0].slots.is_empty());
    let mut session = WorkspaceSession::new_ephemeral();
    assert!(Document::load(&source, "itemshop/ambiguous.shp", View::Shop).is_err());
    session.load_source_sync(source);
    session
        .apply_visual_fields(
            &empty,
            &[],
            Some(ShopSlotChange::Place {
                tab: 0,
                index: 0,
                item_id: 101,
            }),
        )
        .unwrap();
    let source = session.source_clone().unwrap();
    let source = source.read().unwrap();
    let (_, filled) = read(&source, "itemshop/empty.shp");
    assert_eq!(filled.tabs.len(), 1);
    assert_eq!(filled.tabs[0].slots[0].0, 101);
    let (_, nested) = read(&source, "itemshop/nested.shp");
    assert_eq!(nested.tabs.len(), 2);
    assert!(nested.tabs[0].shares_page(&nested.tabs[1]));
    assert_eq!(nested.tabs[0].category, Some(51));
    assert_eq!(nested.tabs[0].slots[0].0, 101);
    assert_eq!(nested.tabs[1].category, Some(52));
    assert_eq!(nested.tabs[1].slots[0].0, 102);
}

#[test]
fn compact_shelf_moves_to_the_end_without_inventing_empty_tokens() {
    let mut session = WorkspaceSession::new_ephemeral();
    session.load_source_sync(fixture());
    let source = session.source_clone().unwrap();
    let path = "itemshop/market.shp";
    let document = Document::load(&source.read().unwrap(), path, View::Shop).unwrap();
    session
        .apply_visual_fields(
            &document,
            &[],
            Some(ShopSlotChange::MoveToEnd { tab: 0, from: 0 }),
        )
        .unwrap();
    let document = Document::load(&source.read().unwrap(), path, View::Shop).unwrap();
    let Detail::Shop(shop) = document.detail else {
        panic!("shop")
    };
    assert_eq!(
        shop.tabs[0]
            .slots
            .iter()
            .map(|(id, _)| *id)
            .collect::<Vec<_>>(),
        [102, 101]
    );
    assert!(shop.tabs[1].slots.is_empty());
}

#[test]
fn nul_terminated_plain_items_are_previewed_but_not_rewritten() {
    let raw = b"[name] `Material`\r\n[icon] `item/test.img` 5\r\n\0";
    let path = "stackable/material.stk";
    let source = Source::Classic(ClassicPack::from_memory_files(
        b"demo".to_vec(),
        1,
        CLASSIC_XOR_KEY,
        TextEncoding::UTF8,
        &[(path, raw), ("stackable/binary.stk", b"[name] `a\0b`\n\0")],
    ));
    let doc = Document::load(&source, path, View::Item).unwrap();
    assert!(!doc.editable);
    let Detail::Item(item) = doc.detail else {
        unreachable!()
    };
    assert!(item.partial_tail);
    assert_eq!(item.name, "Material");
    assert_eq!(item.icon.unwrap().frame, 5);
    assert_eq!(source.read_file(path), raw);
    assert!(Document::load(&source, "stackable/binary.stk", View::Item).is_err());
}

#[test]
fn aligned_classic_tail_is_read_only_and_never_removed() {
    let mut table = StringTable::new(TextEncoding::UTF8);
    let mut raw = compile(
        &mut table,
        "#PVF_File\n[name]\n`Item`\n[icon]\n`item/test.img`\t2\n",
    )
    .unwrap();
    assert_eq!(raw.len() % 4, 3);
    raw.push(0xa3);
    let path = "equipment/sample.equ";
    let source = Source::Classic(ClassicPack::from_memory_files(
        b"demo".to_vec(),
        1,
        CLASSIC_XOR_KEY,
        TextEncoding::UTF8,
        &[
            ("stringtable.bin", &table.create_string_table()),
            (path, &raw),
            ("itemshop/vendor.shp", &raw),
            ("equipment/truncated.equ", &raw[..raw.len() - 2]),
        ],
    ));
    let doc = Document::load(&source, path, View::Item).unwrap();
    assert!(!doc.editable);
    let Detail::Item(item) = doc.detail else {
        unreachable!()
    };
    assert!(item.partial_tail);
    assert_eq!(item.name, "Item");
    assert_eq!(item.icon.unwrap().frame, 2);
    assert_eq!(source.read_file(path), raw);
    assert!(Document::load(&source, "equipment/truncated.equ", View::Item).is_err());
    assert!(Document::load(&source, "itemshop/vendor.shp", View::Item).is_err());
}

#[test]
fn quest_structured_condition_reward_drop_and_prereq_edits_roundtrip_text_and_binary() {
    use arad_forge::core::game_data::{
        ClearGoal, ConditionKind, DropSourceKind, HuntEnemyGoal, HuntMonsterGoal,
        QuestConditionData, QuestDropRow, QuestEdit, RewardItem, RewardKind, SeekingGoal,
    };

    let text_script = concat!(
        "#PVF_File\n",
        "[grade]\n`[epic]`\n",
        "[npc index]\n10\n",
        "[complete npc index]\n-1\n",
        "[level]\n5\t20\n",
        "[pre required quest]\n11\n[/pre required quest]\n",
        "[name]\n`Test Quest`\n",
        "[type]\n`[seeking]`\n",
        "[sub type]\n-1\n",
        "[int data]\n101\t5\n[/int data]\n",
        "[reward type]\n`[item]`\n",
        "[reward int data]\n0\t1000\t102\t1\n[/reward int data]\n",
        "[reward selection int data]\n103\t2\n[/reward selection int data]\n",
        "[monster reward item]\n500\t-1\t-1\t101\t1\t25\t5\n[/monster reward item]\n",
    );

    let mut table = StringTable::new(TextEncoding::UTF8);
    // Pre-populate tags & discriminators that Classic binary quest edits will reference.
    let _ = compile(
        &mut table,
        concat!(
            "#PVF_File\n",
            "[type]\n`[seeking]`\t`[meet npc]`\t`[condition under clear]`\t`[hunt monster]`\t`[hunt enemy]`\t`[clear map]`\n",
            "[reward type]\n`[item]`\t`[title]`\t`[job]`\n",
            "[sub type]\n-1\n",
            "[int data]\n0\n[/int data]\n",
            "[reward int data]\n0\n[/reward int data]\n",
            "[reward selection int data]\n0\n[/reward selection int data]\n",
            "[pre required quest]\n-1\n[/pre required quest]\n",
            "[monster reward item]\n0\n[/monster reward item]\n",
            "[enemy reward item]\n0\n[/enemy reward item]\n",
            "[clear reward item]\n0\n[/clear reward item]\n",
        ),
    )
    .unwrap();
    let binary_script = compile(&mut table, text_script).unwrap();
    let strtable_bytes = table.create_string_table();

    for (label, raw) in [
        ("plain-text", text_script.as_bytes().to_vec()),
        ("classic-binary", binary_script),
    ] {
        let path = "quest/edit.qst";
        let mut files: Vec<(&str, &[u8])> = vec![
            (
                "quest/quest.lst",
                b"11 `prev.qst`\n12 `edit.qst`\n13 `other.qst`",
            ),
            ("quest/prev.qst", b"[name] `Prev`\n[grade] `[epic]`\n"),
            ("quest/other.qst", b"[name] `Other`\n[grade] `[epic]`\n"),
            (path, raw.as_slice()),
        ];
        if label == "classic-binary" {
            files.push(("stringtable.bin", strtable_bytes.as_slice()));
        }
        let mut session = WorkspaceSession::new_ephemeral();
        session.load_source_sync(Source::Classic(ClassicPack::from_memory_files(
            b"Script/".to_vec(),
            1,
            CLASSIC_XOR_KEY,
            TextEncoding::UTF8,
            &files,
        )));
        let source = session.source_clone().unwrap();
        let original = source.read().unwrap().read_file(path);
        let load_q = || {
            let doc = Document::load(&source.read().unwrap(), path, View::Quest).unwrap();
            assert!(doc.editable, "{label}: doc must be editable");
            doc
        };

        // 1. Verify initial parse
        let doc = load_q();
        let Detail::Quest(q) = &doc.detail else {
            panic!("{label}")
        };
        assert_eq!(q.condition.kind, ConditionKind::Seeking);
        assert_eq!(q.rewards.kind, RewardKind::Item);
        assert_eq!(
            q.rewards.fixed,
            vec![
                RewardItem::Gold(1000),
                RewardItem::Item { id: 102, count: 1 }
            ]
        );
        assert_eq!(
            q.rewards.selection,
            vec![RewardItem::Item { id: 103, count: 2 }]
        );
        assert_eq!(q.drops.len(), 1);
        assert_eq!(q.drops[0].rate, 25);
        assert_eq!(q.prerequisites, vec![11]);

        // 2. Switch condition across Seeking (with gold) -> ConditionUnderClear -> HuntMonster -> HuntEnemy -> ClearMap -> MeetNpc
        let condition_edits = vec![
            QuestEdit::SetCondition {
                kind: ConditionKind::Seeking,
                sub_type: Some(-1),
                data: QuestConditionData::Seeking(vec![
                    SeekingGoal {
                        item_id: 0,
                        count: 5000,
                    },
                    SeekingGoal {
                        item_id: 101,
                        count: 2,
                    },
                ]),
            },
            QuestEdit::SetCondition {
                kind: ConditionKind::ConditionUnderClear,
                sub_type: Some(6),
                data: QuestConditionData::ConditionUnderClear(ClearGoal {
                    sub_type: 6,
                    dungeon_id: 12,
                    difficulty: 2,
                    param1: Some(3),
                    param2: None,
                }),
            },
            QuestEdit::SetCondition {
                kind: ConditionKind::HuntMonster,
                sub_type: Some(-1),
                data: QuestConditionData::HuntMonster(vec![HuntMonsterGoal {
                    dungeon_id: 12,
                    difficulty: -1,
                    monster_id: 500,
                    count: 3,
                }]),
            },
            QuestEdit::SetCondition {
                kind: ConditionKind::HuntEnemy,
                sub_type: Some(-1),
                data: QuestConditionData::HuntEnemy(vec![HuntEnemyGoal {
                    dungeon_id: 12,
                    difficulty: 1,
                    enemy_id: 900,
                    enemy_type: 2,
                    count: 1,
                }]),
            },
            QuestEdit::SetCondition {
                kind: ConditionKind::ClearMap,
                sub_type: Some(0),
                data: QuestConditionData::ClearMap {
                    map_id: 42,
                    apc_id: Some(7),
                },
            },
            QuestEdit::SetCondition {
                kind: ConditionKind::MeetNpc,
                sub_type: Some(-1),
                data: QuestConditionData::MeetNpc {
                    npc_id: 10,
                    extra: None,
                },
            },
        ];
        for edit in condition_edits {
            let doc = load_q();
            session.apply_quest_edit(&doc, &edit).unwrap();
        }
        let Detail::Quest(q) = load_q().detail else {
            panic!()
        };
        assert_eq!(q.condition.kind, ConditionKind::MeetNpc);
        assert_eq!(
            q.condition.data,
            QuestConditionData::MeetNpc {
                npc_id: 10,
                extra: None
            }
        );

        // 3. Edit rewards (mixed Gold + Item + [job] JobItem + selection, then Title)
        let mixed_rewards = QuestEdit::SetRewards {
            kind: RewardKind::Item,
            fixed: vec![
                RewardItem::Gold(25000),
                RewardItem::Item { id: 102, count: 3 },
                RewardItem::JobItem {
                    id: 200,
                    job: 0,
                    grow_type: -1,
                    count: 1,
                },
            ],
            special_values: Vec::new(),
            selection: vec![
                RewardItem::Item { id: 103, count: 5 },
                RewardItem::JobItem {
                    id: 201,
                    job: 1,
                    grow_type: 2,
                    count: 1,
                },
            ],
        };
        session.apply_quest_edit(&load_q(), &mixed_rewards).unwrap();
        let Detail::Quest(q) = load_q().detail else {
            panic!()
        };
        assert_eq!(q.rewards.fixed.len(), 3);
        assert_eq!(q.rewards.selection.len(), 2);
        assert!(matches!(
            q.rewards.fixed[2],
            RewardItem::JobItem {
                id: 200,
                job: 0,
                grow_type: -1,
                count: 1
            }
        ));

        // 4. Edit drops & SetAllDropRates(100)
        session
            .apply_quest_edit(&load_q(), &QuestEdit::SetAllDropRates(100))
            .unwrap();
        let Detail::Quest(q) = load_q().detail else {
            panic!()
        };
        assert_eq!(q.drops[0].rate, 100);
        session
            .apply_quest_edit(
                &load_q(),
                &QuestEdit::SetDrops {
                    source: DropSourceKind::Monster,
                    rows: vec![QuestDropRow {
                        source: DropSourceKind::Monster,
                        enemy_id: 501,
                        enemy_type: 1,
                        dungeon_id: 12,
                        difficulty: 0,
                        item_id: 101,
                        count: 2,
                        rate: 80,
                        max_owned: 10,
                    }],
                },
            )
            .unwrap();
        let Detail::Quest(q) = load_q().detail else {
            panic!()
        };
        assert_eq!(q.drops.len(), 1);
        assert_eq!((q.drops[0].enemy_id, q.drops[0].rate), (501, 80));

        // 5. Edit prerequisites (update then clear)
        session
            .apply_quest_edit(&load_q(), &QuestEdit::SetPrerequisites(vec![11, 13]))
            .unwrap();
        let Detail::Quest(q) = load_q().detail else {
            panic!()
        };
        assert_eq!(q.prerequisites, vec![11, 13]);
        session
            .apply_quest_edit(&load_q(), &QuestEdit::SetPrerequisites(Vec::new()))
            .unwrap();
        let Detail::Quest(q) = load_q().detail else {
            panic!()
        };
        assert!(q.prerequisites.is_empty());

        // 6. Full undo back to revision 0 restores byte-for-byte original
        session.checkout_history(0).unwrap();
        assert_eq!(source.read().unwrap().read_file(path), original, "{label}");
    }
}

#[test]
fn quest_localized_korean_and_omitted_reward_type_parse_and_edit() {
    use arad_forge::core::game_data::{ConditionKind, QuestEdit, RewardItem, RewardKind};

    let kr_script = concat!(
        "[grade]\n`[epic]`\n",
        "[NPC 인덱스]\n3\n",
        "[선행 퀘스트]\n11\n[/선행 퀘스트]\n",
        "[name]\n`KR Quest`\n",
        "[타입]\n`[구해오기]`\n",
        "[정수 자료]\n101\t4\n[/정수 자료]\n",
        "[보상 정수 자료]\n0\t500\t102\t2\n[/보상 정수 자료]\n",
        "[몬스터 보상 아이템]\n500\t-1\t-1\t101\t1\t30\t4\n[/몬스터 보상 아이템]\n",
    );
    let path = "quest/kr.qst";
    let mut session = WorkspaceSession::new_ephemeral();
    session.load_source_sync(Source::Classic(ClassicPack::from_memory_files(
        b"Script/".to_vec(),
        1,
        CLASSIC_XOR_KEY,
        TextEncoding::UTF8,
        &[
            ("quest/quest.lst", b"20 `kr.qst`"),
            (path, kr_script.as_bytes()),
        ],
    )));
    let source = session.source_clone().unwrap();
    let doc = Document::load(&source.read().unwrap(), path, View::Quest).unwrap();
    let Detail::Quest(q) = &doc.detail else {
        panic!()
    };
    assert_eq!(q.grade, 1);
    assert_eq!(q.condition.kind, ConditionKind::Seeking);
    assert_eq!(q.rewards.kind, RewardKind::Item);
    assert_eq!(
        q.rewards.fixed,
        vec![
            RewardItem::Gold(500),
            RewardItem::Item { id: 102, count: 2 }
        ]
    );
    assert_eq!(q.drops.len(), 1);
    assert_eq!(q.drops[0].rate, 30);

    session
        .apply_quest_edit(&doc, &QuestEdit::SetAllDropRates(100))
        .unwrap();
    let doc2 = Document::load(&source.read().unwrap(), path, View::Quest).unwrap();
    let Detail::Quest(q2) = &doc2.detail else {
        panic!()
    };
    assert_eq!(q2.drops[0].rate, 100);
    assert!(
        String::from_utf8(source.read().unwrap().read_file(path))
            .unwrap()
            .contains("[몬스터 보상 아이템]")
    );
}

#[test]
fn quest_season4_regions_drop_guards_inline_sections_and_multi_or_prereqs() {
    use arad_forge::core::game_data::{
        ClearGoal, ConditionKind, DropSourceKind, QuestConditionData, QuestEdit, RewardKind,
    };

    // 1. Season 4 condition + EventCreatureEvolution isolation + duplicate/malformed drop guard + multi-OR prereqs
    let s4_script = concat!(
        "[grade]\n\t`[challenge]`\n",
        "[npc index]\n\t12\n",
        "[level]\n\t80\t86\n",
        "[pre required quest]\n\t100\n[/pre required quest]\n",
        "[pre required quest]\n\t200\n[/pre required quest]\n",
        "[monster reward item]\n\t500\t-1\t-1\t101\t1\t50\t1\n[/monster reward item]\n",
        "[monster reward item]\n\t501\t-1\t-1\t102\t1\t50\t1\n[/monster reward item]\n",
        "[enemy reward item]\n\t1\t2\t3\n[/enemy reward item]\n",
        "[type]\n\t`[clear a dungeon]`\n",
        "[sub type]\n\t6\n",
        "[int data]\n\t11008\t-1\t11009\t-1\n[/int data]\n",
        "[reward type]\n\t`[event creature evolution]`\n",
        "[reward int data]\n\t1\n[/reward int data]\n",
        "[reward selection int data]\n\t9001\t9002\n[/reward selection int data]\n",
    );
    // 2. Inline tags + empty closed prereq section
    let inline_script = concat!(
        "[grade]\n\t`[epic]`\n",
        "[npc index]\n\t5\n",
        "[level]\n\t10\t99\n",
        "[pre required quest]\n[/pre required quest]\n",
        "[type] `[seeking]` [int data] 101 2 [/int data]\n",
        "[reward type]\n\t`[item]`\n",
        "[reward int data]\n\t0\t100\n[/reward int data]\n",
    );
    let mut session = WorkspaceSession::new_ephemeral();
    session.load_source_sync(Source::Classic(ClassicPack::from_memory_files(
        b"Script/".to_vec(),
        1,
        CLASSIC_XOR_KEY,
        TextEncoding::UTF8,
        &[
            ("n_quest/quest.lst", b"1 `s4.qst`\n2 `inline.qst`\n"),
            ("n_quest/s4.qst", s4_script.as_bytes()),
            ("n_quest/inline.qst", inline_script.as_bytes()),
        ],
    )));
    let source = session.source_clone().unwrap();

    let doc = Document::load(&source.read().unwrap(), "n_quest/s4.qst", View::Quest).unwrap();
    let Detail::Quest(q) = &doc.detail else {
        panic!()
    };
    assert_eq!(q.condition.kind, ConditionKind::ClearDungeon);
    assert_eq!(q.rewards.kind, RewardKind::EventCreatureEvolution);
    // EventCreatureEvolution selection pairs must NOT pollute `q.items`.
    assert!(!q.items.iter().any(|(id, _)| *id == 9001 || *id == 9002));
    // Duplicate Monster drop section & malformed Enemy drop section must be non-editable.
    assert!(!q.can_edit_drops(DropSourceKind::Monster));
    assert!(!q.can_edit_drops(DropSourceKind::Enemy));
    assert!(!q.can_edit_all_drops());
    assert!(q.can_edit_drops(DropSourceKind::Clear));
    assert!(q.can_clear_prerequisites());

    // Clearing multi-OR prerequisites empties first group and removes extra closed group.
    session
        .apply_quest_edit(&doc, &QuestEdit::SetPrerequisites(Vec::new()))
        .unwrap();
    let after_s4 = String::from_utf8(source.read().unwrap().read_file("n_quest/s4.qst")).unwrap();
    assert_eq!(after_s4.matches("[pre required quest]").count(), 1);
    let doc_after = Document::load(&source.read().unwrap(), "n_quest/s4.qst", View::Quest).unwrap();
    let Detail::Quest(q_after) = &doc_after.detail else {
        panic!()
    };
    assert!(q_after.prerequisites.is_empty());
    assert!(q_after.prerequisites_editable);

    // Inline `[type] `[seeking]` [int data]` + inserting `[sub type]` must not splice inside `[int data]`.
    let inline_doc =
        Document::load(&source.read().unwrap(), "n_quest/inline.qst", View::Quest).unwrap();
    session
        .apply_quest_edit(
            &inline_doc,
            &QuestEdit::SetCondition {
                kind: ConditionKind::ConditionUnderClear,
                sub_type: Some(6),
                data: QuestConditionData::ConditionUnderClear(ClearGoal {
                    sub_type: 6,
                    dungeon_id: 10,
                    difficulty: 2,
                    param1: Some(1),
                    param2: None,
                }),
            },
        )
        .unwrap();
    let inline_doc2 =
        Document::load(&source.read().unwrap(), "n_quest/inline.qst", View::Quest).unwrap();
    let Detail::Quest(qi) = &inline_doc2.detail else {
        panic!()
    };
    assert_eq!(qi.condition.kind, ConditionKind::ConditionUnderClear);
    assert_eq!(qi.condition.sub_type, Some(6));
}

#[test]
fn item_codex_parses_cross_version_stats_effects_cards_recipes_packages_and_part_sets() {
    use arad_forge::core::game_data::{AvatarOption, ItemKind, SkillEffect, UseEffectLink, Visual};

    let source = Source::Classic(ClassicPack::from_memory_files(
        b"codex-test".to_vec(),
        1,
        CLASSIC_XOR_KEY,
        TextEncoding::UTF8,
        &[
            (
                "equipment/equipment.lst",
                b"101 `character/swordman/weapon/katana/soul.equ`\n102 `character/fighter/at_avatar/belt/ribbon.equ`\n103 `character/common/coat/cloth/kr2006.equ`\n",
            ),
            (
                "equipment/character/swordman/weapon/katana/soul.equ",
                concat!(
                    "[name] `裂创心灵之刃`\n",
                    "[name2] `Soul Cutter`\n",
                    "[basic explain] `攻击时有 5%% 几率触发特效\\n多行说明`\n",
                    "[flavor text] `古老的刀刃`\n",
                    "[equipment type] `[weapon]` 22\n",
                    "[item group name] `katana`\n",
                    "[usable job]\n`[swordman]`\n`[demonic swordman]`\n[/usable job]\n",
                    "[attach type] `[sealing]`\n",
                    "[rarity] 4\n[minimum level] 55\n[anti evil] 34\n[durability] 35\n",
                    "[equipment physical attack] 420 450\n",
                    "[separate attack] 310\n",
                    "[attack speed] 20\n",
                    "[fire attack] 12\n",
                    "[elemental property] `[fire element]`\n",
                    "[part set index] 20010\n",
                    "[skill levelup]\n`[swordman]` 8 2\n[/skill levelup]\n",
                    "[skill data up]\n`[swordman]` 8 `[dungeon type]` `[cooltime]` 0 `+` -1200\n[/skill data up]\n",
                    "[if]\n[attack success] 1\n[equipment upgrade] 10\n[/if]\n",
                    "[then]\n[target] `enemy`\n[probability] 5\n[active status] `burn` 55\n[duration] 5000\n[/then]\n",
                    "[item aura]\n`hp max` `+` 150 300\n[/item aura]\n",
                )
                .as_bytes(),
            ),
            (
                "equipment/character/fighter/at_avatar/belt/ribbon.equ",
                concat!(
                    "[name] `高级腰带装扮`\n",
                    "[equipment type] `[waist avatar]` 0\n",
                    "[usable job]\n`[at fighter]`\n[/usable job]\n",
                    "[rarity] 1\n",
                    "[avatar type select]\n7 0 2 `[D socket]` `[D socket]`\n[/avatar type select]\n",
                    "[avatar select ability]\n",
                    "0 `[ELEMENT_TOLERANCE_FIRE]` `+` 25\n",
                    "1 `[ATTACK_SPEED]` `+` 50\n",
                    "2 `[SKILL_LEVEL]` `[swordman]` 8 1\n",
                    "[/avatar select ability]\n",
                )
                .as_bytes(),
            ),
            (
                "equipment/character/common/coat/cloth/kr2006.equ",
                concat!(
                    "[이름] `초기 로브`\n",
                    "[귀속] `자유`\n",
                    "[사용 가능 직업]\n`모두`\n[/사용 가능 직업]\n",
                    "[장비 타입] `상의` 14\n",
                    "[장비 물리 방어] +120\n",
                    "[아바타 선택 능력치]\n`화속성 저항` `+` 20.00\n[/아바타 선택 능력치]\n",
                )
                .as_bytes(),
            ),
            (
                "etc/equipmentpartset.etc",
                concat!(
                    "[equipment part set]\n20010\n`character/partset/demo_set.equ`\n",
                    "`武器部位` `[weapon]` 1 0\n[/equipment part set]\n",
                )
                .as_bytes(),
            ),
            (
                "equipment/character/partset/demo_set.equ",
                concat!(
                    "[set name] `异界套装`\n",
                    "[piece set ability]\n3\n",
                    "[parameter basic explain] `[三段斩]冷却时间 -1.2秒\\n攻击力 +20%%`\n",
                    "[/piece set ability]\n",
                )
                .as_bytes(),
            ),
            (
                "skill/swordmanskill.lst",
                b"8 `swordman/triple_slash.skl`\n",
            ),
            (
                "skill/swordman/triple_slash.skl",
                "[name] `三段斩`\n".as_bytes(),
            ),
            (
                "stackable/stackable.lst",
                b"201 `monstercard/boss_card.stk`\n202 `recipe/v23_rcp.stk`\n203 `potion.stk`\n204 `box_select.stk`\n205 `emblem/plat.stk`\n",
            ),
            (
                "stackable/monstercard/boss_card.stk",
                concat!(
                    "[name] `机械牛卡片`\n[rarity] 3\n",
                    "[stackable type] `[material expert job]` 1\n",
                    "[string data]\n`Interface/MonsterCard/MonsterCard_image.img`\n`[weapon]`\n`[amulet]`\n[/string data]\n",
                    "[int data]\n12 50001\n[/int data]\n",
                    "[enchant]\n[fire attack] 20\n[/enchant]\n",
                )
                .as_bytes(),
            ),
            (
                "stackable/recipe/v23_rcp.stk",
                concat!(
                    "[name] `高版本设计图`\n[stackable type] `[recipe]` 1\n[creation rate] 850\n",
                    "[string data]\n`[craftmanship]`\n[/string data]\n",
                    "[input item]\n0 50000 203 10\n[/input item]\n",
                    "[output item]\n101 1\n[/output item]\n",
                )
                .as_bytes(),
            ),
            (
                "stackable/potion.stk",
                concat!(
                    "[name] `神圣祝福药水`\n[stackable type] `[waste]` 1\n",
                    "[hp recovery] `%` 30 1000 `myself`\n",
                    "[stat change]\n`+` 50 `strength`\n[/stat change]\n",
                    "[stat change duration] 60000 `party`\n",
                    "[buff] `superarmor` 30000 `myself`\n",
                    "[consume item]\n201 1\n[/consume item]\n",
                )
                .as_bytes(),
            ),
            (
                "stackable/box_select.stk",
                concat!(
                    "[name] `自选礼盒`\n[stackable type] `[booster selection]` 0\n",
                    "[booster selection num] 2\n",
                    "[booster select category]\n0 0\n",
                    "[recommend]\n1 101\n",
                    "[equipment]\n101 1 102 1\n[/equipment]\n",
                    "[/booster select category]\n",
                )
                .as_bytes(),
            ),
            (
                "stackable/emblem/plat.stk",
                concat!(
                    "[name] `白金徽章`\n[stackable type] `[avatar emblem]` 0\n",
                    "[avatar emblem target type]\n`[S socket]`\n[/avatar emblem target type]\n",
                    "[enchant]\n[strength] 8\n[skill levelup]\n`[swordman]` 8 1\n[/skill levelup]\n[/enchant]\n",
                )
                .as_bytes(),
            ),
            (
                "stackable/monstercard/upgrade_card.stk",
                concat!(
                    "[name] `升级卡片`\n[stackable type] `[material expert job]` 1\n",
                    "[string data]\n`Interface/MonsterCard/MonsterCard_image.img`\n`[weapon]`\n[/string data]\n",
                    "[int data]\n28 63525\n[/int data]\n",
                    "[enchant table]\n",
                    "[enchant index]\n0\n[magical defense] 26\n[pvp]\n[magical defense] 26\n[/pvp]\n[/enchant index]\n",
                    "[enchant index]\n1\n[magical defense] 28\n[/enchant index]\n",
                    "[/enchant table]\n",
                )
                .as_bytes(),
            ),
            (
                "stackable/recipe/early_rcp.stk",
                concat!(
                    "[name] `早期配方`\n[stackable type] `[recipe]` 2\n",
                    "[string data]\n`[chemistry]`\n[/string data]\n",
                    "[int data]\n2 201 3 203 5 1 101 30 1 184 1\n[/int data]\n",
                )
                .as_bytes(),
            ),
            (
                "stackable/throw/mine.stk",
                "[name] `地雷`\n[stackable type] `[set]` 3\n".as_bytes(),
            ),
            (
                "stackable/bead/fair_bead.stk",
                concat!(
                    "[name] `力量宝珠`\n[stackable type] `[enchant waste]` 0\n",
                    "[monster card id] 202\n[usable world] `[fair]`\n",
                    "[target item id] 101\n",
                )
                .as_bytes(),
            ),
            (
                "equipment/character/swordman/weapon/club/ax.equ",
                concat!(
                    "[name] `战斧`\n[equipment type] `[weapon]` 22\n",
                    "[physical attack] 35\n[equipment physical attack] 400\n",
                    "[add equipment physical attack] 123 123\n",
                    "[stuck] -2.0\n[active status] `[stun]` 5.0 3\n",
                    "[need material] 203 50\n",
                    "[pvp]\n[physical attack] 10\n[/pvp]\n",
                )
                .as_bytes(),
            ),
        ],
    ));

    let index = GameIndex::build(&source);
    assert!(index.part_sets.contains_key(&20010));
    let (_, _, sname) = index.find_skill("swordman", 8).unwrap();
    assert_eq!(sname, Some("三段斩"));

    // 1. Rich weapon
    let Detail::Item(weapon) = Document::load(
        &source,
        "equipment/character/swordman/weapon/katana/soul.equ",
        View::Item,
    )
    .unwrap()
    .detail
    else {
        panic!("expected item")
    };
    assert_eq!(weapon.kind, ItemKind::Equipment);
    assert_eq!(weapon.part, "weapon");
    assert_eq!(weapon.subtype, "katana");
    assert_eq!(weapon.name2.as_deref(), Some("Soul Cutter"));
    assert_eq!(
        weapon.basic_explain.as_deref(),
        Some("攻击时有 5% 几率触发特效\n多行说明")
    );
    assert!(weapon.stats.iter().any(|s| s == "物理攻击力 +420 ~ +450"));
    assert!(weapon.stats.iter().any(|s| s == "独立攻击力 +310"));
    assert!(weapon.stats.iter().any(|s| s == "攻击速度 +2%"));
    assert!(weapon.stats.iter().any(|s| s == "火属性强化 +12"));
    assert!(weapon.stats.iter().any(|s| s == "火属性攻击"));
    assert_eq!(weapon.skill_effects.len(), 2);
    assert!(matches!(
        &weapon.skill_effects[0],
        SkillEffect::LevelUp { job, skill_id: 8, delta: 2 } if job == "swordman"
    ));
    assert_eq!(weapon.conditional_effects.len(), 1);
    assert!(weapon.conditional_effects[0].contains("攻击命中时"));
    assert!(weapon.conditional_effects[0].contains("强化等级 +10"));
    assert!(weapon.conditional_effects[0].contains("施加【灼烧】Lv.55"));
    assert_eq!(weapon.aura_effects, ["光环：HP MAX +150（范围 300）"]);
    assert_eq!(weapon.part_set_index, Some(20010));

    let part_set_view = Visual::for_part_set(
        &source,
        &index,
        "equipment/character/swordman/weapon/katana/soul.equ",
        20010,
        false,
    );
    assert_eq!(part_set_view.title, "异界套装");
    assert_eq!(part_set_view.formatted_bonuses.len(), 1);
    assert_eq!(part_set_view.formatted_bonuses[0].0, "3 件套装");
    assert!(
        part_set_view.formatted_bonuses[0]
            .1
            .iter()
            .any(|l| l.contains("攻击力 +20%"))
    );

    // 2. Avatar selectable abilities + sockets
    let Detail::Item(avatar) = Document::load(
        &source,
        "equipment/character/fighter/at_avatar/belt/ribbon.equ",
        View::Item,
    )
    .unwrap()
    .detail
    else {
        panic!()
    };
    assert_eq!(avatar.kind, ItemKind::Avatar);
    assert_eq!(avatar.avatar_sockets, ["蓝色孔 (D)", "蓝色孔 (D)"]);
    assert_eq!(
        avatar.avatar_options,
        [
            AvatarOption::Stat("火属性抗性 +25".into()),
            AvatarOption::Stat("攻击速度 +5%".into()),
            AvatarOption::SkillLevel {
                job: "swordman".into(),
                skill_id: 8,
                delta: 1,
            },
        ]
    );

    // 3. 2006 Korean tags
    let Detail::Item(kr) = Document::load(
        &source,
        "equipment/character/common/coat/cloth/kr2006.equ",
        View::Item,
    )
    .unwrap()
    .detail
    else {
        panic!()
    };
    assert_eq!(kr.name, "초기 로브");
    assert_eq!(kr.part, "coat");
    assert_eq!(kr.attach_type.as_deref(), Some("可自由交易"));
    assert!(kr.stats.iter().any(|s| s == "物理防御力 +120"));
    assert_eq!(
        kr.avatar_options,
        [AvatarOption::Stat("火属性抗性 +20".into())]
    );

    // 4. Monster card
    let Detail::Item(card) =
        Document::load(&source, "stackable/monstercard/boss_card.stk", View::Item)
            .unwrap()
            .detail
    else {
        panic!()
    };
    assert_eq!(card.kind, ItemKind::Card);
    assert!(
        card.stats.is_empty(),
        "enchant block must not leak into base stats"
    );
    let mc = card.monster_card.unwrap();
    assert_eq!(mc.monster_id, Some(50001));
    assert_eq!(mc.slots, ["武器", "项链"]);
    assert_eq!(mc.image.unwrap().frame, 12);
    assert_eq!(card.enchant, ["火属性强化 +20"]);

    // 5. Higher-version V23 recipe (`[input item]` / `[output item]`)
    let Detail::Item(rcp) = Document::load(&source, "stackable/recipe/v23_rcp.stk", View::Item)
        .unwrap()
        .detail
    else {
        panic!()
    };
    assert_eq!(rcp.kind, ItemKind::Recipe);
    let recipe = rcp.recipe.unwrap();
    assert_eq!(recipe.craft_skill.as_deref(), Some("工艺"));
    assert_eq!(recipe.creation_rate, Some(850));
    assert_eq!(recipe.gold, 50000);
    assert_eq!(recipe.materials, [(203, 10)]);
    assert_eq!(recipe.products, [(101, 1)]);

    // 6. Consumable use effects
    let Detail::Item(pot) = Document::load(&source, "stackable/potion.stk", View::Item)
        .unwrap()
        .detail
    else {
        panic!()
    };
    assert_eq!(pot.kind, ItemKind::Consumable);
    assert!(
        pot.use_effects
            .iter()
            .any(|e| e.text == "使用时恢复 HP 30%")
    );
    assert!(pot.use_effects.iter().any(|e| e.text == "力量 +50"));
    assert!(
        pot.use_effects
            .iter()
            .any(|e| e.text == "以上效果持续 1分钟（全队）")
    );
    assert!(
        pot.use_effects
            .iter()
            .any(|e| e.text == "获得霸体状态（30秒）")
    );
    assert!(
        pot.use_effects
            .iter()
            .any(|e| e.link == Some(UseEffectLink::Item(201)) && e.count == Some(1))
    );

    // 7. Selection box package
    let Detail::Item(box_item) = Document::load(&source, "stackable/box_select.stk", View::Item)
        .unwrap()
        .detail
    else {
        panic!()
    };
    assert_eq!(box_item.kind, ItemKind::BoxOrJar);
    let pkg = box_item.package.unwrap();
    assert_eq!(pkg.selection_num, Some(2));
    assert_eq!(pkg.categories.len(), 1);
    assert_eq!(pkg.categories[0].recommend, [101]);
    assert_eq!(pkg.categories[0].items, [(101, 1), (102, 1)]);

    // 8. Platinum emblem
    let Detail::Item(emb) = Document::load(&source, "stackable/emblem/plat.stk", View::Item)
        .unwrap()
        .detail
    else {
        panic!()
    };
    assert_eq!(emb.kind, ItemKind::Emblem);
    assert_eq!(emb.emblem_sockets, ["白金孔 (S)"]);
    assert!(emb.enchant.iter().any(|s| s == "力量 +8"));
    assert!(emb.enchant.iter().any(|s| s.contains("技能 #8")));

    // 9. Higher-version `[enchant table]` upgradable card
    let Detail::Item(upgrade_card) = Document::load(
        &source,
        "stackable/monstercard/upgrade_card.stk",
        View::Item,
    )
    .unwrap()
    .detail
    else {
        panic!()
    };
    assert_eq!(upgrade_card.kind, ItemKind::Card);
    assert!(
        upgrade_card.stats.is_empty(),
        "enchant table must not leak into base stats"
    );
    assert_eq!(
        upgrade_card.enchant,
        ["初始：精神 +26", "升级 +1：精神 +28"]
    );

    // 10. Early 2006–2008 `[recipe]` with trailing byproduct tuple
    let Detail::Item(early_rcp) =
        Document::load(&source, "stackable/recipe/early_rcp.stk", View::Item)
            .unwrap()
            .detail
    else {
        panic!()
    };
    let er = early_rcp.recipe.unwrap();
    assert_eq!(er.materials, [(201, 3), (203, 5)]);
    assert_eq!(er.products, [(101, 30)]);

    // 11. Placeable `[set]` throwable stays Consumable, not BoxOrJar
    let Detail::Item(mine) = Document::load(&source, "stackable/throw/mine.stk", View::Item)
        .unwrap()
        .detail
    else {
        panic!()
    };
    assert_eq!(mine.kind, ItemKind::Consumable);

    // 12. Enchant bead links to monster card & usable world
    let Detail::Item(bead) = Document::load(&source, "stackable/bead/fair_bead.stk", View::Item)
        .unwrap()
        .detail
    else {
        panic!()
    };
    assert_eq!(bead.kind, ItemKind::Bead);
    assert_eq!(bead.monster_card_id, Some(202));
    assert_eq!(bead.usable_world.as_deref(), Some("公平决斗场专用"));
    assert_eq!(bead.bead_target_items, [101]);

    // 13. Equipment additive stats, stuck->hit rate, top active status, pvp isolation, and need material
    let Detail::Item(ax) = Document::load(
        &source,
        "equipment/character/swordman/weapon/club/ax.equ",
        View::Item,
    )
    .unwrap()
    .detail
    else {
        panic!()
    };
    assert!(ax.stats.iter().any(|s| s == "力量 +35"));
    assert!(ax.stats.iter().any(|s| s == "附加物理攻击力 +123"));
    assert!(ax.stats.iter().any(|s| s == "命中率 +2%"));
    assert_eq!(ax.pvp_stats, ["力量 +10"]);
    assert_eq!(ax.exchange_materials, [(203, 50)]);
    assert!(
        ax.conditional_effects
            .iter()
            .any(|s| s.contains("【眩晕】") && s.contains("Lv.3"))
    );
}

#[test]
fn item_codex_regression_fixes_for_dates_boosters_enchants_usages_and_skills() {
    use arad_forge::core::game_data::{Item, ItemKind};

    assert_eq!(
        ItemKind::from_path("equipment/creature/artifact_red/red_art.equ"),
        ItemKind::PetEquipment
    );
    assert_eq!(
        ItemKind::from_path("equipment/creature/pet.equ"),
        ItemKind::Creature
    );

    let source = Source::Classic(ClassicPack::from_memory_files(
        b"codex-reg".to_vec(),
        1,
        CLASSIC_XOR_KEY,
        TextEncoding::UTF8,
        &[
            (
                "equipment/equipment.lst",
                b"1001 `character/swordman/weapon/ssword/sealed.equ`\n",
            ),
            (
                "equipment/character/swordman/weapon/ssword/sealed.equ",
                concat!(
                    "[name] `魔法封印短剑`\n",
                    "[equipment type] `[weapon]` 22\n",
                    "[attach type] 2\n",
                    "[usable period] 7\n",
                    "[expiration date] 1241038800\n",
                    "[random option] 1\n",
                    "[physical attack] 0\n",
                    "[magical attack] 50\n",
                )
                .as_bytes(),
            ),
            (
                "stackable/stackable.lst",
                concat!(
                    "2001 `gift_fixed.stk`\n",
                    "2002 `gift_rand.stk`\n",
                    "2003 `card_cond.stk`\n",
                    "2004 `rcp_bead.stk`\n",
                    "2005 `auto_bead.stk`\n",
                    "2006 `flag_gem.stk`\n",
                    "2007 `instant_use.stk`\n",
                    "2008 `gold_kaleido.stk`\n",
                )
                .as_bytes(),
            ),
            (
                "stackable/gift_fixed.stk",
                concat!(
                    "[name] `固定礼包`\n[stackable type] `[booster]` 0\n",
                    "[expiration date] `2014-01-01 00:00:00`\n",
                    "[need material]\n2006 5\n[/need material]\n",
                    "[booster info]\n",
                    "[etc]\n1 2006 10000 1\n[/etc]\n",
                    "[etc]\n1 2007 10000 2\n[/etc]\n",
                    "[/booster info]\n",
                )
                .as_bytes(),
            ),
            (
                "stackable/gift_rand.stk",
                concat!(
                    "[name] `混合随机礼盒`\n[stackable type] `[booster random]` 0\n",
                    "[booster info]\n",
                    "[cera]\n2 2008 10000 3\n[/cera]\n",
                    "[etc]\n2 2006 3000 1 2007 7000 1\n[/etc]\n",
                    "[item]\n1 2003 5000 1 2005 5000 1\n[/item]\n",
                    "[/booster info]\n",
                )
                .as_bytes(),
            ),
            (
                "stackable/card_cond.stk",
                concat!(
                    "[name] `带条件卡片`\n[stackable type] `[material expert job]` 1\n",
                    "[string data]\n`Interface/MonsterCard/MonsterCard_image.img`\n`[weapon]`\n[/string data]\n",
                    "[int data]\n1 9001\n[/int data]\n",
                    "[enchant]\n",
                    "[if]\n[attack success] 1\n[/if]\n",
                    "[then]\n[probability] 10\n[/then]\n",
                    "[strength] 15\n",
                    "[/enchant]\n",
                )
                .as_bytes(),
            ),
            (
                "stackable/rcp_bead.stk",
                concat!(
                    "[name] `宝珠配方`\n[stackable type] `[recipe]` 1\n",
                    "[input item]\n2006 2\n[/input item]\n",
                    "[bead item]\n2007 3\n[/bead item]\n",
                    "[output item]\n2005 1\n[/output item]\n",
                )
                .as_bytes(),
            ),
            (
                "stackable/auto_bead.stk",
                concat!(
                    "[name] `自动宝珠`\n[stackable type] `[auto enchant]` 0\n",
                    "[monster card id] 2003\n",
                    "[target item id] 1001\n",
                )
                .as_bytes(),
            ),
            (
                "stackable/flag_gem.stk",
                "[name] `守护珠`\n[stackable type] `[flag gem]` 0\n".as_bytes(),
            ),
            (
                "stackable/instant_use.stk",
                "[name] `即用道具`\n[stackable type] `[waste instant item]` 0\n".as_bytes(),
            ),
            (
                "stackable/gold_kaleido.stk",
                "[name] `黄金调级箱`\n[stackable type] `[gold kaleido]` 0\n".as_bytes(),
            ),
            ("skill/commonskill.lst", b"8 `common/leap.skl`\n"),
            ("skill/common/leap.skl", "[name] `跃翔`\n".as_bytes()),
            ("skill/lancerskill.lst", b"12 `lancer/thrust.skl`\n"),
            ("skill/lancer/thrust.skl", "[name] `突刺`\n".as_bytes()),
            (
                "monster/boss.mob",
                concat!(
                    "[name] `机械牛`\n",
                    "[common champion drop item]\n2006 100\n[/common champion drop item]\n",
                    "[independent drop]\n",
                    "2003 0 0 0 0 0 0 0 0 0 0 0 0 0\n",
                    "[list]\n2005 50\n[/list]\n",
                    "[/independent drop]\n",
                )
                .as_bytes(),
            ),
        ],
    ));

    let index = GameIndex::build(&source);
    assert!(
        index
            .item_by_path("equipment/character/swordman/weapon/ssword/sealed.equ")
            .is_some()
    );
    assert_eq!(
        index.find_skill("all", 8).and_then(|(_, _, n)| n),
        Some("跃翔")
    );
    assert_eq!(
        index
            .find_skill("demoniclancer", 12)
            .and_then(|(_, _, n)| n),
        Some("突刺")
    );

    let sealed = Item::read(
        &source,
        "equipment/character/swordman/weapon/ssword/sealed.equ",
    )
    .unwrap();
    assert_eq!(sealed.attach_type.as_deref(), Some("无法交易 / 不可丢弃"));
    assert_eq!(sealed.usable_period, Some(7));
    assert_eq!(
        sealed.expiration_date.as_deref(),
        Some("2009-04-29 21:00 UTC")
    );
    assert!(sealed.random_option);
    assert!(!sealed.stats.iter().any(|s| s.contains("力量")));
    assert!(sealed.stats.iter().any(|s| s == "智力 +50"));

    let fixed = Item::read(&source, "stackable/gift_fixed.stk").unwrap();
    assert_eq!(
        fixed.expiration_date.as_deref(),
        Some("2014-01-01 00:00:00")
    );
    assert_eq!(fixed.exchange_materials, [(2006, 5)]);
    assert!(fixed.use_effects.is_empty());
    assert!(fixed.prize_pool.is_none());
    assert_eq!(fixed.package.unwrap().guaranteed, [(2006, 1), (2007, 2)]);

    let rand_box = Item::read(&source, "stackable/gift_rand.stk").unwrap();
    assert_eq!(rand_box.package.unwrap().guaranteed, [(2008, 6)]);
    let pool = rand_box.prize_pool.unwrap();
    assert_eq!(pool.rate_base, Some(1_000_000));
    assert_eq!(
        pool.prizes,
        [
            (2006, 300_000, 1),
            (2007, 700_000, 1),
            (2003, 500_000, 1),
            (2005, 500_000, 1),
        ]
    );

    let cond_card = Item::read(&source, "stackable/card_cond.stk").unwrap();
    assert!(cond_card.enchant.iter().any(|s| s == "力量 +15"));

    let rcp = Item::read(&source, "stackable/rcp_bead.stk").unwrap();
    assert_eq!(rcp.recipe.unwrap().bead_materials, [(2007, 3)]);

    assert_eq!(
        Item::read(&source, "stackable/auto_bead.stk").unwrap().kind,
        ItemKind::Bead
    );
    assert_eq!(
        Item::read(&source, "stackable/flag_gem.stk").unwrap().kind,
        ItemKind::Emblem
    );
    assert_eq!(
        Item::read(&source, "stackable/instant_use.stk")
            .unwrap()
            .kind,
        ItemKind::Consumable
    );
    assert_eq!(
        Item::read(&source, "stackable/gold_kaleido.stk")
            .unwrap()
            .kind,
        ItemKind::Consumable
    );
}

#[test]
#[ignore = "requires ARAD_FORGE_AUDIT_ROOTS pointing to real PVF directories"]
fn audit_real_pvf_item_codex_compatibility() {
    use arad_forge::core::game_data::{Item, ItemKind, ItemSummary, Visual};
    use arad_forge::core::media::ImagePackLibrary;
    use arad_forge::core::text::EncodingChoice;
    use std::collections::BTreeMap;
    use std::path::{Path, PathBuf};

    fn collect_pvfs(root: &Path, out: &mut Vec<PathBuf>) {
        if root.is_file() {
            if root
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("pvf"))
            {
                out.push(root.to_path_buf());
            }
            return;
        }
        let Ok(rd) = std::fs::read_dir(root) else {
            return;
        };
        let mut entries: Vec<PathBuf> = rd.flatten().map(|e| e.path()).collect();
        entries.sort();
        for p in entries {
            if p.is_dir() {
                collect_pvfs(&p, out);
            } else if p.extension().is_some_and(|e| e.eq_ignore_ascii_case("pvf")) {
                out.push(p);
            }
        }
    }

    let roots_env = std::env::var("ARAD_FORGE_AUDIT_ROOTS")
        .expect("set ARAD_FORGE_AUDIT_ROOTS to semicolon-separated PVF roots");
    let mut pvfs = Vec::new();
    for part in roots_env
        .split(';')
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        collect_pvfs(Path::new(part), &mut pvfs);
    }
    assert!(!pvfs.is_empty(), "no .pvf files discovered");
    eprintln!("=== Auditing {} PVF archives ===", pvfs.len());

    let mut open_failures = Vec::new();
    let mut unknown_stk_tags: BTreeMap<String, usize> = BTreeMap::new();
    let mut unknown_equ_tags: BTreeMap<String, usize> = BTreeMap::new();
    let mut total_sampled = 0usize;
    let mut total_read_err = 0usize;
    let mut total_empty_name = 0usize;
    let mut total_partial_tail = 0usize;
    let mut avatar_ok = 0usize;
    let mut avatar_warn = 0usize;
    let mut avatar_warnings_sample: Vec<(String, String, String)> = Vec::new();

    for pvf in &pvfs {
        let label = pvf
            .parent()
            .and_then(|d| d.file_name())
            .map(|n| {
                format!(
                    "{}/{}",
                    n.to_string_lossy(),
                    pvf.file_name().unwrap().to_string_lossy()
                )
            })
            .unwrap_or_else(|| pvf.file_name().unwrap().to_string_lossy().into_owned());
        let source = match Source::open(pvf, EncodingChoice::Auto) {
            Ok(s) => s,
            Err(e) => {
                eprintln!("[OPEN_ERR] {label}: {e}");
                open_failures.push((label, e));
                continue;
            }
        };
        let index = GameIndex::build(&source);
        let n_items = index.items.len();
        let step = (n_items / 1500).max(1);
        let mut sampled = 0usize;
        let mut read_err = 0usize;
        let mut empty_name = 0usize;
        let mut partial_tail = 0usize;
        let mut other_count = 0usize;
        let mut err_samples = Vec::new();

        for i in (0..n_items).step_by(step) {
            let entry = &index.items[i];
            sampled += 1;
            let _sum = ItemSummary::read(&source, &entry.path);
            let Some(item) = Item::read(&source, &entry.path) else {
                read_err += 1;
                if err_samples.len() < 3 {
                    err_samples.push(entry.path.clone());
                }
                continue;
            };
            if item.name.trim().is_empty() {
                empty_name += 1;
            }
            if item.partial_tail {
                partial_tail += 1;
            }
            if item.kind == ItemKind::Other {
                other_count += 1;
                if let Some(raw) = &item.stackable_type_raw {
                    *unknown_stk_tags.entry(raw.clone()).or_default() += 1;
                } else if let Some(raw) = &item.equipment_type_raw {
                    *unknown_equ_tags.entry(raw.clone()).or_default() += 1;
                }
            }
        }

        // If sibling ImagePacks2 exists, probe up to 8 diverse avatars
        let mut av_info = String::new();
        if let Some(packs_dir) = pvf
            .parent()
            .map(|d| d.join("ImagePacks2"))
            .filter(|d| d.is_dir())
            && let Some(packs) = ImagePackLibrary::open(&packs_dir)
        {
            let mut tested = 0usize;
            let mut ok = 0usize;
            let mut warn = 0usize;
            for i in (0..n_items).step_by((n_items / 400).max(1)) {
                if tested >= 8 {
                    break;
                }
                let entry = &index.items[i];
                if !entry.path.ends_with(".equ") || !entry.path.contains("avatar") {
                    continue;
                }
                let Some(item) = Item::read(&source, &entry.path) else {
                    continue;
                };
                if !item.is_avatar {
                    continue;
                }
                tested += 1;
                let vis = Visual::single_avatar(&source, &entry.path);
                if let Some(req) = vis.outfit {
                    if let Some(rendered) = req.render(&packs) {
                        if rendered.width > 0 && rendered.height > 0 && rendered.layers > 0 {
                            ok += 1;
                        } else {
                            warn += 1;
                            if avatar_warnings_sample.len() < 20 {
                                avatar_warnings_sample.push((
                                    label.clone(),
                                    entry.path.clone(),
                                    format!(
                                        "empty outfit ({}x{}, layers={}/{})",
                                        rendered.width,
                                        rendered.height,
                                        rendered.layers,
                                        rendered.expected
                                    ),
                                ));
                            }
                        }
                    } else {
                        warn += 1;
                        if avatar_warnings_sample.len() < 20 {
                            avatar_warnings_sample.push((
                                label.clone(),
                                entry.path.clone(),
                                "render returned None".into(),
                            ));
                        }
                    }
                } else if let Some(w) = vis.warning {
                    // Clear/aurora avatars have expected informational messages
                    if !w.contains("透明") && !w.contains("光环装扮") {
                        warn += 1;
                        if avatar_warnings_sample.len() < 20 {
                            avatar_warnings_sample.push((label.clone(), entry.path.clone(), w));
                        }
                    } else {
                        ok += 1;
                    }
                }
            }
            avatar_ok += ok;
            avatar_warn += warn;
            av_info = format!(" | avatars={ok}/{tested} (warn={warn})");
        }

        total_sampled += sampled;
        total_read_err += read_err;
        total_empty_name += empty_name;
        total_partial_tail += partial_tail;

        eprintln!(
            "[OK] {label} | {} | files={} | items={} | sampled={} | err={} | empty_name={} | tail={} | other={}{av_info}",
            source.kind_label(),
            source.file_count(),
            n_items,
            sampled,
            read_err,
            empty_name,
            partial_tail,
            other_count
        );
        if !err_samples.is_empty() {
            eprintln!("     err_samples: {err_samples:?}");
        }
    }

    eprintln!("\n=== Audit Summary ===");
    eprintln!(
        "PVFs: {} total, {} open_err | sampled={} | read_err={} | empty_name={} | partial_tail={} | avatars_ok={}/{}",
        pvfs.len(),
        open_failures.len(),
        total_sampled,
        total_read_err,
        total_empty_name,
        total_partial_tail,
        avatar_ok,
        avatar_ok + avatar_warn
    );
    if !open_failures.is_empty() {
        eprintln!("Open failures:");
        for (l, e) in &open_failures {
            eprintln!("  - {l}: {e}");
        }
    }
    if !unknown_stk_tags.is_empty() {
        let mut v: Vec<_> = unknown_stk_tags.into_iter().collect();
        v.sort_by_key(|a| std::cmp::Reverse(a.1));
        eprintln!("Unclassified [stackable type] tags (top 25):");
        for (k, c) in v.into_iter().take(25) {
            eprintln!("  {c:>5}  {k}");
        }
    }
    if !unknown_equ_tags.is_empty() {
        let mut v: Vec<_> = unknown_equ_tags.into_iter().collect();
        v.sort_by_key(|a| std::cmp::Reverse(a.1));
        eprintln!("Unclassified [equipment type] tags (top 25):");
        for (k, c) in v.into_iter().take(25) {
            eprintln!("  {c:>5}  {k}");
        }
    }
    if !avatar_warnings_sample.is_empty() {
        eprintln!("Avatar warnings sample:");
        for (l, p, w) in &avatar_warnings_sample {
            eprintln!("  - {l} :: {p} => {w}");
        }
    }
}

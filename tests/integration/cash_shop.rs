// SPDX-License-Identifier: GPL-3.0-only
use arad_forge::{
    core::{
        archive::{
            Source,
            classic::{ClassicPack, compiler::compile, tables::StringTable},
            crypto::CLASSIC_XOR_KEY,
        },
        game_data::{
            CashEdit, CashListing, CashRuleKind, CashShop, CashShopFormat, Detail, Document,
            GameIndex, View,
        },
        text::TextEncoding,
    },
    service::WorkspaceSession,
};

const STANDALONE: &str = "cashshop/arad_cashshop.shp";
const INDEXED: &str = "cashshop/sudden_shop.shp";
const CATALOG: &str = "etc/newcashshop.etc";

pub(super) fn fixture() -> Source {
    fixture_with(&[])
}

fn fixture_with(extra_entries: &[(&str, &str)]) -> Source {
    let mut table = StringTable::new(TextEncoding::UTF8);
    let mut entries: Vec<_> = [
        (
            STANDALONE,
            "[NPC]\n43\n[item group index]\n1\n[sell item]\n1001\t202\t5\t0\t0\t250\t`复活币`\t0\t3\t20.5\n[/sell item]\n[item group index]\n2\n[sell item]\n1002\t203\t1\t0\t0\t400\t`扩展券`\t0\t0\t16\n[/sell item]",
        ),
        ("cashshop/cashshop.lst", "12\t`sudden_shop.shp`\n"),
        (
            INDEXED,
            "[item]\n3001\t401\t1\t0\t0\t450\t`限时契约`\t1\t2\n[avatar list]\n5001\t`[swordman]`\t501\t3\t1000\n[/avatar list]\n[mileage item]\n5002\t2\t202\t5\t100\t`复活币`\t1\n[/mileage item]\n[cargo upgrade kit]\n5003\t203\t1\t0\t0\t100\t`扩展券`\t0\t0\n[/cargo upgrade kit]\n[cho service]\n5004\t401\t1\t0\t0\t250\t`限时契约`\t0\t51001\n[/cho service]\n[shop button list and sequence]\n`exit`\n[/shop button list and sequence]\n",
        ),
        (
            CATALOG,
            "[shop button list and sequence]\n`item`\n[/shop button list and sequence]\n[npc info]\n`Map/Npc/NpcFace01.img`\t12\n[avatar]\n7001\t801\t1\t0\t0\t-1\n7002\t801\t2\t0\t0\t-1\n[coin]\n7003\t1\t10\t0\t0\t880\t`复活币`\t2\n[item]\n7004\t401\t1\t0\t0\t100\t`契约`\t0\t0\t31\t32\t33\n[package]\n7005\t402\t0\t0\t500\t`礼包`\t0\t0\t-1\t-1\t255\n[gift disallowance]\n7005\n[/gift disallowance]\n[cart disallowance]\n[/cart disallowance]\n[weapon avatar]\n7006\t801\t300\t1\t3\t0\t0\t-1\t-1\n[/weapon avatar]\n",
        ),
        (
            "etc/newcashshop.etc.jap",
            "[national avatar]\n7008\t801\t1\t0\t0\t-1\t22\n[national item]\n7009\t401\t1\t0\t0\t100\t`有效`\t0\t0\n7010\t402\t1\t0\t0\t200\t`缺列`\t0\n[weapon avatar]\n7011\t801\t100\t1\t3\t0\t0\t-1\n[/weapon avatar]\n",
        ),
        ("itemshop/normal.shp", "[NPC]\n1\n[sell item]\n401\n"),
        ("stackable/stackable.lst", "202\t`revive.stk`\n203\t`expand.stk`\n211\t`box1.stk`\n212\t`box2.stk`\n213\t`box3.stk`\n214\t`box4.stk`\n215\t`box5.stk`\n"),
        ("stackable/revive.stk", "[name]\n`复活币`\n"),
        ("stackable/expand.stk", "[name]\n`扩展券`\n"),
        ("stackable/box1.stk", "[name]\n`春季礼盒`\n[stackable type]\n`[booster]`\n"),
        ("stackable/box2.stk", "[name]\n`夏季礼盒`\n[stackable type]\n`[booster selection]`\n"),
        ("stackable/box3.stk", "[name]\n`秋季礼盒`\n[stackable type]\n`[booster]`\n"),
        ("stackable/box4.stk", "[name]\n`冬季礼盒`\n[stackable type]\n`[booster]`\n"),
        ("stackable/box5.stk", "[name]\n`活动礼盒`\n[stackable type]\n`[cera booster]`\n"),
        ("equipment/equipment.lst", "801\t`avatar.equ`\n"),
        ("equipment/avatar.equ", "[name]\n`经典剑`\n[equipment type]\n`[weapon avatar]`\n[usable job]\n`[swordman]`\n"),
        ("cashshop/empty.shp", "[item group index]\n1\n[sell item]\n1010\t202\t1\t0\t0\t250\t`复活币`\t0\t3\t20.5\n[/sell item]\n[item group index]\n2\n[sell item]\n[/sell item]\n"),
    ]
    .into_iter()
    .chain(extra_entries.iter().copied())
    .map(|(path, script)| {
        (
            path,
            compile(&mut table, &format!("#PVF_File\n{script}")).unwrap(),
        )
    })
    .collect();
    entries.push(("stringtable.bin", table.create_string_table()));
    let refs: Vec<_> = entries.iter().map(|(p, b)| (*p, b.as_slice())).collect();
    Source::Classic(ClassicPack::from_memory_files(
        b"test-cash-shop".to_vec(),
        1,
        CLASSIC_XOR_KEY,
        TextEncoding::UTF8,
        &refs,
    ))
}

#[test]
fn cash_listing_add_replace_and_policy_roundtrip() {
    let mut session = WorkspaceSession::new_ephemeral();
    session.load_source_sync(fixture());
    let shared = session.source_clone().unwrap();
    let load = |path| Document::load(&shared.read().unwrap(), path, View::CashShop).unwrap();
    let source = load(STANDALONE);
    let original = shared.read().unwrap().read_file(STANDALONE);
    let listing = |append_id| CashEdit::Listing {
        section: 0,
        row: 0,
        item: 203,
        item_path: "stackable/expand.stk".into(),
        append_id,
        price: Some(369),
    };
    assert!(
        session
            .apply_cash_edit(&source, &listing(Some(1002)))
            .is_err()
    );
    session
        .apply_cash_edit(&source, &listing(Some(1003)))
        .unwrap();
    assert!(session.apply_cash_edit(&source, &listing(None)).is_err());
    let doc = load(STANDALONE);
    let rows = cash_shop(&doc).sections[0].products.as_ref().unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(
        (
            rows[1].id,
            rows[1].item,
            rows[1].name.as_str(),
            rows[1].price
        ),
        (1003, 203, "扩展券", Some(369))
    );
    assert_eq!(rows[1].extra, rows[0].extra);
    session.apply_cash_edit(&doc, &listing(None)).unwrap();
    let doc = load(STANDALONE);
    let row = &cash_shop(&doc).sections[0].products.as_ref().unwrap()[0];
    assert_eq!((row.id, row.item, row.name.as_str()), (1001, 203, "扩展券"));
    session.checkout_history(0).unwrap();
    assert_eq!(shared.read().unwrap().read_file(STANDALONE), original);

    let doc = load(CATALOG);
    for (kind, blocked) in [(CashRuleKind::Cart, true), (CashRuleKind::Gift, false)] {
        let doc = load(CATALOG);
        session
            .apply_cash_edit(
                &doc,
                &CashEdit::Rule {
                    kind,
                    section: 3,
                    row: 0,
                    blocked,
                },
            )
            .unwrap();
        let edited = load(CATALOG);
        let rule = cash_shop(&edited)
            .rules
            .iter()
            .find(|rule| rule.kind == kind)
            .unwrap();
        assert_eq!(rule.blocks(7005), blocked);
    }
    assert_eq!(
        cash_shop(&doc).sections[3].products.as_ref().unwrap()[0].price,
        Some(500)
    );
}

fn cash_shop(doc: &Document) -> &CashShop {
    match &doc.detail {
        Detail::CashShop(shop) => shop,
        _ => panic!("expected cash shop"),
    }
}

#[test]
fn cash_shop_index_and_record_layouts() {
    let src = fixture();
    let index = GameIndex::build(&src);
    assert_eq!(index.shops.len(), 1);
    assert_eq!(index.cash_shops.len(), 5);
    assert!(
        index
            .cash_shops
            .iter()
            .any(|e| e.path == INDEXED && e.id == Some(12))
    );
    for (path, format, records) in [
        (STANDALONE, CashShopFormat::Standalone, 2),
        (INDEXED, CashShopFormat::Indexed, 5),
        (CATALOG, CashShopFormat::Catalog, 6),
        ("etc/newcashshop.etc.jap", CashShopFormat::Catalog, 1),
    ] {
        let doc = Document::load(&src, path, View::CashShop).unwrap();
        let shop = cash_shop(&doc);
        assert_eq!(shop.format, format);
        assert_eq!(
            shop.sections
                .iter()
                .filter_map(|s| s.products.as_ref())
                .map(Vec::len)
                .sum::<usize>(),
            records,
        );
    }
    let doc = Document::load(&src, STANDALONE, View::CashShop).unwrap();
    assert_eq!(cash_shop(&doc).sections[1].group, Some(2));
    let doc = Document::load(&src, "etc/newcashshop.etc.jap", View::CashShop).unwrap();
    assert_eq!(
        cash_shop(&doc).sections[0].products.as_ref().unwrap()[0].extra,
        ["22"]
    );
    assert!(cash_shop(&doc).sections[1].products.is_none());
    assert!(cash_shop(&doc).sections[2].products.is_none());
    assert!(Document::load(&src, "itemshop/normal.shp", View::CashShop).is_err());
}

#[test]
fn cash_mileage_append_preserves_exchange_type_and_uses_mileage_price() {
    let mut session = WorkspaceSession::new_ephemeral();
    session.load_source_sync(fixture());
    let shared = session.source_clone().unwrap();
    let load = || Document::load(&shared.read().unwrap(), INDEXED, View::CashShop).unwrap();
    let doc = load();
    let shop = cash_shop(&doc);
    let section = shop
        .sections
        .iter()
        .position(|section| section.tag == "mileage item")
        .unwrap();
    let original = &shop.sections[section].products.as_ref().unwrap()[0];
    assert_eq!(
        (original.item, original.price, original.price_unit()),
        (202, Some(100), "里程")
    );
    session
        .apply_cash_edit(
            &doc,
            &CashEdit::Append {
                section,
                listings: vec![CashListing {
                    id: 5005,
                    item: 203,
                    price: Some(60),
                }],
                gift_boxes: false,
            },
        )
        .unwrap();
    let updated = load();
    let added = &cash_shop(&updated).sections[section]
        .products
        .as_ref()
        .unwrap()[1];
    assert_eq!((added.id, added.item, added.price), (5005, 203, Some(60)));
    for label in ["兑换类型", "数量", "限购组"] {
        let value = |product: &arad_forge::core::game_data::CashProduct| {
            product
                .fields
                .iter()
                .find(|field| field.label == label)
                .unwrap()
                .value
                .clone()
        };
        assert_eq!(value(added), value(original));
    }
}

#[test]
fn cash_append_preserves_rows_and_rejects_a_partial_batch() {
    let mut session = WorkspaceSession::new_ephemeral();
    session.load_source_sync(fixture());
    let shared = session.source_clone().unwrap();
    let load = |path| Document::load(&shared.read().unwrap(), path, View::CashShop).unwrap();
    let original = shared.read().unwrap().read_file(CATALOG);
    let bulk = |items: &[i32]| CashEdit::Append {
        section: 3,
        listings: items
            .iter()
            .enumerate()
            .map(|(i, &item)| CashListing {
                id: 7012 + i as i32,
                item,
                price: Some(480),
            })
            .collect(),
        gift_boxes: true,
    };
    let doc = load(CATALOG);
    for items in [[211, 202], [211, 211], [211, 9999]] {
        assert!(session.apply_cash_edit(&doc, &bulk(&items)).is_err());
        assert_eq!(shared.read().unwrap().read_file(CATALOG), original);
    }
    session.apply_cash_edit(&doc, &bulk(&[211, 212])).unwrap();
    let doc = load(CATALOG);
    let packages = cash_shop(&doc).sections[3].products.as_ref().unwrap();
    assert_eq!(
        packages
            .iter()
            .map(|p| (p.id, p.item, p.price))
            .collect::<Vec<_>>(),
        [
            (7005, 402, Some(500)),
            (7012, 211, Some(480)),
            (7013, 212, Some(480))
        ]
    );
    assert_eq!(packages[1].name, "春季礼盒");
    assert_eq!(packages[2].extra, packages[0].extra);
    session.checkout_history(0).unwrap();
    assert_eq!(shared.read().unwrap().read_file(CATALOG), original);
    session.checkout_history(1).unwrap();
    let doc = load(CATALOG);
    assert_eq!(
        cash_shop(&doc).sections[3].products.as_ref().unwrap().len(),
        3
    );

    let empty = "cashshop/empty.shp";
    let doc = load(empty);
    assert!(
        cash_shop(&doc).sections[1]
            .products
            .as_ref()
            .unwrap()
            .is_empty()
    );
    session
        .apply_cash_edit(
            &doc,
            &CashEdit::Append {
                section: 1,
                listings: vec![CashListing {
                    id: 1011,
                    item: 203,
                    price: Some(275),
                }],
                gift_boxes: false,
            },
        )
        .unwrap();
    let doc = load(empty);
    assert_eq!(
        cash_shop(&doc).sections[1].products.as_ref().unwrap()[0].name,
        "扩展券"
    );
}

#[test]
fn cash_shop_discovers_localized_lists_and_known_product_tables() {
    let path = "cashshop/local.shp";
    let source = fixture_with(&[
        ("cashshop/cashshop.jap.lst", "`local.shp`\t456"),
        (
            path,
            "[creature coupon]\n1\t202\t1\t0\t0\t60\t`Coupon`\t0\t0\n[/creature coupon]",
        ),
        (
            "etc/newcashshop.etc.kor",
            "[아바타]\n11\t801\t1\t0\t0\t-1\n[/아바타]\n[코인]\n12\t1\t10\t0\t0\t60\t`Coin`\t0\n[/코인]\n[아이템]\n13\t202\t1\t0\t0\t60\t`Item`\t0\t0\n[/아이템]\n[package Avatar Pack]\n14\t211\t0\t0\t60\t`Pack`\t2\t0\t-1\t-1\t0\t51\t90\t6\n[/package Avatar Pack]",
        ),
    ]);
    let index = GameIndex::build(&source);
    assert!(
        index
            .cash_shops
            .iter()
            .any(|entry| entry.path == path && entry.id == Some(456))
    );
    let doc = Document::load(&source, path, View::CashShop).unwrap();
    assert_eq!(cash_shop(&doc).format, CashShopFormat::Indexed);
    let row = &cash_shop(&doc).sections[0].products.as_ref().unwrap()[0];
    assert_eq!((row.item, row.price), (202, Some(60)));
    let doc = Document::load(&source, "etc/newcashshop.etc.kor", View::CashShop).unwrap();
    let sections = &cash_shop(&doc).sections;
    assert_eq!(
        sections
            .iter()
            .map(|section| section.tag.as_str())
            .collect::<Vec<_>>(),
        ["avatar", "coin", "item", "package avatar pack",]
    );
    assert_eq!(
        sections[3].products.as_ref().unwrap()[0].extra,
        ["-1", "-1", "0", "51", "90", "6"]
    );
}

#[test]
fn cash_shop_rejects_invalid_identity_changes_and_ambiguous_avatar_width() {
    let path = "etc/newcashshop.etc.chi";
    let mut script = "[avatar]\n".to_owned();
    for row in 0..7 {
        let age = if row == 3 { -1 } else { 1 };
        script.push_str(&format!("1\t1\t1\t1\t1\t{age}\n"));
    }
    script.push_str("[/avatar]\n");
    let mut session = WorkspaceSession::new_ephemeral();
    session.load_source_sync(fixture_with(&[(path, &script)]));
    let shared = session.source_clone().unwrap();
    let read = |path| shared.read().unwrap().read_file(path);
    let original_avatar = read(path);
    let original_shop = read(STANDALONE);
    let avatar = Document::load(&shared.read().unwrap(), path, View::CashShop).unwrap();
    let rows = cash_shop(&avatar).sections[0].products.as_ref().unwrap();
    assert_eq!(rows.len(), 7);
    let age = rows[3]
        .fields
        .iter()
        .find(|f| f.label == "年龄限制")
        .unwrap();
    assert!(
        session
            .apply_visual_fields(&avatar, &[(age, "1")], None)
            .is_err()
    );
    assert_eq!(read(path), original_avatar);
    let doc = Document::load(&shared.read().unwrap(), STANDALONE, View::CashShop).unwrap();
    let row = &cash_shop(&doc).sections[0].products.as_ref().unwrap()[0];
    for label in ["商品编号", "物品 ID"] {
        let field = row.fields.iter().find(|f| f.label == label).unwrap();
        assert!(
            session
                .apply_visual_fields(&doc, &[(field, "203")], None)
                .is_err()
        );
    }
    let mismatched = CashEdit::Listing {
        section: 0,
        row: 0,
        item: 203,
        item_path: "stackable/revive.stk".into(),
        append_id: Some(1003),
        price: None,
    };
    assert!(session.apply_cash_edit(&doc, &mismatched).is_err());
    assert_eq!(read(STANDALONE), original_shop);
}

#[test]
fn cash_shop_preserves_linked_button_tokens_when_reordered_or_removed() {
    let path = "etc/newcashshop.etc.chi";
    let mut session = WorkspaceSession::new_ephemeral();
    session.load_source_sync(fixture_with(&[(
        path,
        "[shop button list and sequence]\n<13::package``>\t`item`\n[/shop button list and sequence]\n[item]\n1\t202\t1\t0\t0\t100\t`Coin`\t0\t0\n[/item]",
    )]));
    let shared = session.source_clone().unwrap();
    let load = || Document::load(&shared.read().unwrap(), path, View::CashShop).unwrap();
    let read = || shared.read().unwrap().read_file(path);
    let original_len = read().len();
    let original = load();
    let buttons = cash_shop(&original).buttons.as_ref().unwrap();
    let linked = buttons.order[0].clone();
    assert_ne!(linked, "item");
    let order = vec!["item".to_owned(), linked];
    session
        .apply_cash_edit(&original, &CashEdit::Buttons(order.clone()))
        .unwrap();
    let reordered = load();
    assert_eq!(cash_shop(&reordered).buttons.as_ref().unwrap().order, order);
    assert_eq!(read().len(), original_len);
    session
        .apply_cash_edit(&reordered, &CashEdit::Buttons(vec!["item".into()]))
        .unwrap();
    let removed = load();
    assert_eq!(
        cash_shop(&removed).buttons.as_ref().unwrap().order,
        ["item"]
    );
    assert_eq!(read().len() + 10, original_len);
    assert_eq!(
        cash_shop(&removed).sections[0].products.as_ref().unwrap()[0].price,
        Some(100)
    );
}

#[test]
fn cash_shop_numeric_edits_are_local_and_undoable() {
    let mut session = WorkspaceSession::new_ephemeral();
    session.load_source_sync(fixture());
    let shared = session.source_clone().unwrap();
    let doc = Document::load(&shared.read().unwrap(), STANDALONE, View::CashShop).unwrap();
    let product = &cash_shop(&doc).sections[0].products.as_ref().unwrap()[0];
    let price = product
        .fields
        .iter()
        .find(|f| f.label == "点券价格")
        .unwrap();
    let original = shared.read().unwrap().read_file(STANDALONE);
    assert!(
        session
            .apply_visual_fields(&doc, &[(price, "-5")], None)
            .is_err()
    );
    session
        .apply_visual_fields(&doc, &[(price, "260")], None)
        .unwrap();
    assert!(
        session
            .apply_visual_fields(&doc, &[(price, "270")], None)
            .is_err()
    );
    let changed = shared.read().unwrap().read_file(STANDALONE);
    let mut expected = original.clone();
    let offset = expected
        .windows(5)
        .position(|w| w == [2, 250, 0, 0, 0])
        .unwrap();
    expected[offset + 1..offset + 5].copy_from_slice(&260_i32.to_le_bytes());
    assert_eq!(changed, expected);
    let doc = Document::load(&shared.read().unwrap(), STANDALONE, View::CashShop).unwrap();
    let shop = cash_shop(&doc);
    let first = &shop.sections[0].products.as_ref().unwrap()[0];
    assert_eq!(first.price, Some(260));
    assert_eq!(first.extra, ["20.5"]);
    assert_eq!(
        shop.sections[1].products.as_ref().unwrap()[0].price,
        Some(400)
    );
    session.checkout_history(0).unwrap();
    assert_eq!(shared.read().unwrap().read_file(STANDALONE), original);
    session.checkout_history(1).unwrap();
    assert_eq!(shared.read().unwrap().read_file(STANDALONE), changed);
}

// SPDX-License-Identifier: GPL-3.0-only
use arad_forge::{
    core::game_data::{Detail, Document, GameIndex, View},
    service::UserPrefs,
    ui::AradForgeApp,
};
use cpui::{Context, Offscreen, TextScale, Theme};

fn present(ctx: &Context, label: &str) -> bool {
    ctx.accessibility()
        .nodes
        .iter()
        .any(|(_, node)| node.label() == Some(label) || node.value() == Some(label))
}

pub(super) fn click(
    ctx: &mut Context,
    target: &mut Offscreen,
    app: &mut AradForgeApp,
    label: &str,
) -> cpui::FrameOutput {
    let tree = ctx.accessibility();
    let bounds = tree
        .nodes
        .iter()
        .find_map(|(_, node)| {
            (node.label() == Some(label))
                .then(|| node.bounds())
                .flatten()
        })
        .or_else(|| {
            tree.nodes.iter().find_map(|(_, node)| {
                (node.value() == Some(label))
                    .then(|| node.bounds())
                    .flatten()
            })
        })
        .unwrap_or_else(|| panic!("missing control: {label}"));
    assert!(bounds.x1 - bounds.x0 > 4.0 && bounds.y1 - bounds.y0 > 4.0);
    ctx.input.pointer = Some((
        ((bounds.x0 + bounds.x1) / 2.0) as f32,
        ((bounds.y0 + bounds.y1) / 2.0) as f32,
    ));
    ctx.frame(target, app);
    ctx.input.pressed = true;
    ctx.input.down = true;
    ctx.frame(target, app);
    ctx.input.down = false;
    ctx.input.released = true;
    ctx.frame(target, app)
}

fn open_shop(ctx: &mut Context, target: &mut Offscreen, app: &mut AradForgeApp, label: &str) {
    click(ctx, target, app, "可视化");
    click(ctx, target, app, "商城");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(45);
    while !present(ctx, label) {
        assert!(
            std::time::Instant::now() < deadline,
            "missing storefront {label}"
        );
        ctx.frame(target, app);
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    click(ctx, target, app, label);
    ctx.frame(target, app);
}

pub(super) fn screenshot(target: &mut Offscreen, path: impl AsRef<std::path::Path>) {
    let shot = target.snapshot();
    // The title bar displays the directory containing the loaded PVF.
    let top = 40;
    let rgba: Vec<_> = shot
        .pixels
        .iter()
        .skip((top * shot.width) as usize)
        .flat_map(|&p| [(p >> 16) as u8, (p >> 8) as u8, p as u8, (p >> 24) as u8])
        .collect();
    let png =
        arad_forge::core::media::encode_rgba_png(shot.width, shot.height - top, &rgba).unwrap();
    std::fs::write(path, png).unwrap();
}

fn client_roots() -> Vec<std::path::PathBuf> {
    let roots = std::env::var_os("ARAD_FORGE_CASH_NPK_CLIENTS").expect("client directory list");
    let roots: Vec<_> = std::env::split_paths(&roots).collect();
    assert_eq!(roots.len(), 4);
    roots
}

#[test]
#[ignore = "requires four client directories in ARAD_FORGE_CASH_NPK_CLIENTS"]
fn real_cash_shop_npk_indices() {
    use arad_forge::core::media::{ImagePackLibrary, ImgDocument};
    let paths = [
        "sprite/interface/cashshop/cashshopimg.img",
        "sprite/interface/cashshop/newcashshop.img",
        "sprite/interface/newstyle/windows/cerashop/cs_shop/cs_shop.img",
        "sprite/interface2/cs_shop/cs_shop.img",
    ];
    for (case, (root, path)) in client_roots().iter().zip(paths).enumerate() {
        let lib = ImagePackLibrary::open(root).expect("mount client NPKs");
        let (blob, pack) = lib.read_img_blob(path).expect("find cash shop IMG");
        let doc = ImgDocument::parse(&blob).expect("parse cash shop IMG");
        println!("{pack}/{path}: {} frames", doc.frame_count());
        let expected: &[usize] = match case {
            0 => &[49],
            1 => &[109, 111],
            _ => &[203],
        };
        assert!(
            expected.contains(&doc.frame_count()),
            "client {}: {path}",
            case + 1
        );
    }
}

#[test]
#[ignore = "requires the two Japanese CeraShop clients in ARAD_FORGE_CASH_NPK_CLIENTS"]
fn real_jp_cash_shop_pack_variants() {
    use arad_forge::core::{archive::npk::NpkArchive, media::ImgDocument};
    let clients = client_roots();
    let mut common = None;
    for (case, client) in clients[2..].iter().enumerate() {
        let root = client.join("ImagePacks2");
        for name in [
            "sprite_interface2_cs_shop_japan.NPK",
            "sprite_interface2_cs_shop.NPK",
            "sprite_interface_newstyle_windows_cerashop_cs_shop.NPK",
        ] {
            let pack = NpkArchive::open(&root.join(name)).unwrap();
            assert!(!pack.entries.is_empty());
            for entry in &pack.entries {
                let raw = pack.read_slice(&entry.path_lower).unwrap();
                let doc = ImgDocument::parse(raw).unwrap();
                match entry.path_lower.as_str() {
                    "sprite/interface2/cs_shop/cs_shop_add_jp.img" => {
                        assert_eq!(doc.frame_count(), [35, 26][case]);
                    }
                    "sprite/interface2/cs_shop/japan/roulette_btn.img" => {
                        assert_eq!(doc.frame_count(), [33, 39][case]);
                    }
                    "sprite/interface/newstyle/windows/cerashop/cs_shop/cs_shop.img"
                        if case == 0 =>
                    {
                        common = Some(raw.to_vec());
                    }
                    "sprite/interface2/cs_shop/cs_shop.img" if case == 1 => {
                        assert!(
                            common.as_deref() == Some(raw),
                            "common CeraShop IMG differs"
                        );
                    }
                    _ => {}
                }
                let frames: Vec<_> = doc
                    .frames
                    .iter()
                    .filter(|meta| meta.width >= 550 && meta.height >= 350)
                    .map(|m| (m.index, m.width, m.height, m.key_x, m.key_y))
                    .collect();
                println!(
                    "JP {} {name}/{}: {} frames, large panels: {frames:?}",
                    case + 1,
                    entry.path_lower,
                    doc.frame_count()
                );
            }
        }
    }
}

#[test]
#[ignore = "requires four client directories in ARAD_FORGE_CASH_NPK_CLIENTS"]
fn real_jp60_cash_shop_offscreen_layout_and_save() {
    real_cash_shop_offscreen_layout(0, &client_roots()[0]);
}

#[test]
#[ignore = "requires four client directories in ARAD_FORGE_CASH_NPK_CLIENTS"]
fn real_cn_s4_cash_shop_offscreen_layout_and_save() {
    real_cash_shop_offscreen_layout(1, &client_roots()[1]);
}

#[test]
#[ignore = "requires four client directories in ARAD_FORGE_CASH_NPK_CLIENTS"]
fn real_jp_s4a3_cash_shop_offscreen_layout_and_save() {
    real_cash_shop_offscreen_layout(2, &client_roots()[2]);
}

#[test]
#[ignore = "requires ARAD_FORGE_CASH_SAO_PVF and ARAD_FORGE_CASH_NPK_CLIENTS"]
fn real_sao_cash_shop_offscreen_layout_and_save() {
    real_cash_shop_offscreen_layout(3, &client_roots()[3]);
}

#[test]
#[ignore = "requires the Korean client directory in ARAD_FORGE_CASH_KR_CLIENT"]
fn real_kr_cash_shop_offscreen_layout_and_save() {
    let root = std::env::var_os("ARAD_FORGE_CASH_KR_CLIENT").expect("Korean client directory");
    real_cash_shop_offscreen_layout(4, std::path::Path::new(&root));
}

fn check_real_item_editor(
    ctx: &mut Context,
    target: &mut Offscreen,
    app: &mut AradForgeApp,
    index: &GameIndex,
    case: usize,
    output: Option<&std::path::Path>,
) {
    let (entry, name, frame) = {
        let shared = app.session.source_clone().unwrap();
        let source = shared.read().unwrap();
        let packs = app.session.media.packs().unwrap();
        index
            .items
            .iter()
            .find_map(|entry| {
                let name = index.item_name(entry);
                let has_local_text = name.chars().any(|c| match case {
                    1 => ('\u{4e00}'..='\u{9fff}').contains(&c),
                    4 => ('\u{ac00}'..='\u{d7a3}').contains(&c),
                    _ => ('\u{3041}'..='\u{30fa}').contains(&c),
                });
                if name.contains('\u{fffd}') || !has_local_text {
                    return None;
                }
                let icon = Document::item_icon(&source, &entry.path)?;
                let image = icon.decode(packs)?;
                (image.width > 1 && image.height > 1).then_some((entry, name, icon.frame))
            })
            .expect("a localized item with a decodable icon from the matching client")
    };
    app.select_file(&entry.path);
    ctx.frame(target, app);
    assert!(present(ctx, "文件编辑器"));
    assert!(!app.session.selected_raw.is_empty());
    let text = app.editor.text();
    assert!(text.contains("[name]"));
    assert!(text.contains("[icon]"));
    // The plain text editor keeps the original link in early scripts.
    let linked_name = text.lines().find_map(|line| {
        let token = line.trim().strip_prefix("[name]")?.trim();
        let (group, key) = token
            .strip_prefix('<')?
            .strip_suffix('>')?
            .split_once("::")?;
        app.session.resolve_string_link(group.parse().ok()?, key)
    });
    assert!(
        text.contains(name)
            || linked_name
                .as_deref()
                .is_some_and(|text| text.starts_with(name)),
        "item name missing: {name:?}"
    );
    if let Some(output) = output {
        screenshot(
            target,
            output.join(format!("client-{}-script.png", case + 1)),
        );
    }
    click(ctx, target, app, "Hex");
    assert!(ctx.accessibility().nodes.iter().any(|(_, node)| {
        [node.label(), node.value()]
            .into_iter()
            .flatten()
            .any(|text| text.starts_with("OFFSET    00 01"))
    }));
    if let Some(output) = output {
        screenshot(target, output.join(format!("client-{}-hex.png", case + 1)));
    }
    click(ctx, target, app, "内容");
    println!("Client {}: item {name}, IMG frame {frame}", case + 1);
}

fn real_cash_shop_offscreen_layout(case: usize, root: &std::path::Path) {
    use arad_forge::core::{archive::Source, game_data::CashEdit, text::EncodingChoice};

    let layouts = [
        ("初版六格货架", "cash-shop-early.png", 6),
        ("NewCashShop 分类页", "cash-shop-classic.png", 8),
        (
            "新版 CeraShop · JP S4A3",
            "cash-shop-s4a3-weapon-avatar.png",
            8,
        ),
        (
            "新版 CeraShop · JP SAO",
            "cash-shop-sao-weapon-avatar.png",
            10,
        ),
        ("NewCashShop 分类页", "cash-shop-kr.png", 8),
    ];
    let (layout, filename, page_size) = layouts[case];
    let jp_cera = matches!(case, 2 | 3);
    let pvf = if case == 3 {
        std::path::PathBuf::from(
            std::env::var_os("ARAD_FORGE_CASH_SAO_PVF").expect("readable SAO PVF"),
        )
    } else {
        root.join("Script.pvf")
    };
    let source = Source::open(&pvf, EncodingChoice::Auto).unwrap();
    println!(
        "Client {}: {} entries, {:?}",
        case + 1,
        source.file_count(),
        source.effective_encoding()
    );
    let output = std::env::var_os("ARAD_FORGE_CASH_NPK_OUTPUT").map(std::path::PathBuf::from);
    let index = GameIndex::build(&source);
    assert!(
        !index.cash_shops.is_empty(),
        "no cash files in client {}",
        case + 1
    );
    let (entry, doc, section) = index
        .cash_shops
        .iter()
        .filter_map(|entry| {
            let doc = Document::load(&source, &entry.path, View::CashShop).ok()?;
            let Detail::CashShop(shop) = &doc.detail else {
                return None;
            };
            let section = shop
                .sections
                .iter()
                .enumerate()
                .filter(|(_, section)| {
                    (!jp_cera || section.is_weapon_avatar())
                        && section.products.as_ref().is_some_and(|products| {
                            products.len() > page_size
                                && products
                                    .iter()
                                    .take(page_size)
                                    .any(|p| p.price.is_some() && index.item(p.item).is_some())
                        })
                })
                .min_by_key(|(_, section)| section.tag != "item")?
                .0;
            Some((entry, doc, section))
        })
        .min_by_key(|(entry, _, _)| {
            let preferred = [
                "cashshop/arad_cashshop.shp",
                "etc/newcashshop.etc",
                "etc/newcashshop.etc",
                "etc/newcashshop.etc",
                "etc/newcashshop.etc",
            ];
            (entry.path != preferred[case], entry.path.clone())
        })
        .expect("a price-bearing storefront with a full page");
    let Detail::CashShop(shop) = &doc.detail else {
        unreachable!()
    };
    let category = &shop.sections[section];
    let products = category.products.as_ref().unwrap();
    let name = category.group.map_or_else(
        || category.tag.clone(),
        |group| format!("{} · 组 {group}", category.tag),
    );
    let category_label = format!("{} · {name} ({})", section + 1, products.len());
    let (row, product) = products
        .iter()
        .take(page_size)
        .enumerate()
        .find(|(_, product)| product.price.is_some() && index.item(product.item).is_some())
        .unwrap();
    let title = if product.name.trim().is_empty() || product.name.starts_with('[') {
        index
            .item(product.item)
            .map_or("—", |entry| index.item_name(entry))
    } else {
        product.name.trim()
    };
    let price = product.price.unwrap();
    let product_label = format!(
        "{} · {title} · 物品 {} · {price} 点券",
        product.id, product.item
    );
    let leaf = entry.path.rsplit('/').next().unwrap();
    let label = entry
        .id
        .map_or_else(|| leaf.to_owned(), |id| format!("{leaf}  ·  {id}"));
    let mut target = Offscreen::new(1440.0, 960.0, 1.0).unwrap();
    let mut app = AradForgeApp::with_prefs(UserPrefs::default());
    app.load_source_sync(source);
    app.session.mount_image_packs(root).unwrap();
    let mut ctx = Context::new(app.current_cpui_theme());
    ctx.frame(&mut target, &mut app);
    ctx.set_theme(Theme {
        motion: 0.0,
        ..app.current_cpui_theme()
    });
    check_real_item_editor(
        &mut ctx,
        &mut target,
        &mut app,
        &index,
        case,
        output.as_deref(),
    );
    open_shop(&mut ctx, &mut target, &mut app, &label);
    if jp_cera {
        let tab = match category.tag.as_str() {
            "avatar" | "avatar coin" | "avatar list" | "weapon avatar" => "装扮",
            "item" | "coin" | "sell item" => "道具",
            "package" => "礼包",
            "creature" => "宠物",
            "premium" => "增值服务",
            tag => panic!("unexpected storefront category: {tag}"),
        };
        click(
            &mut ctx,
            &mut target,
            &mut app,
            &format!("商城分类 · {tab}"),
        );
        ctx.frame(&mut target, &mut app);
        click(&mut ctx, &mut target, &mut app, "装扮分组 · 武器装扮");
        ctx.frame(&mut target, &mut app);
    } else if section != 0 {
        click(&mut ctx, &mut target, &mut app, "商城分类");
        click(&mut ctx, &mut target, &mut app, &category_label);
        ctx.frame(&mut target, &mut app);
    }
    assert!(
        present(&ctx, layout),
        "client {}: expected {layout} for {} ({})",
        case + 1,
        entry.path,
        shop.format.label()
    );
    assert!(present(&ctx, &format!("2 栏 × {} 行", page_size / 2)));
    let pages = products.len().div_ceil(page_size);
    assert!(present(&ctx, &format!("第 1 / {pages} 页")));
    assert!(present(&ctx, &format!("本页 1–{page_size}")));
    if jp_cera && let Some(output) = &output {
        let name = if case == 2 {
            "cash-shop-s4a3-page.png"
        } else {
            "cash-shop-sao-page.png"
        };
        screenshot(&mut target, output.join(name));
    }
    click(&mut ctx, &mut target, &mut app, "下一页");
    ctx.frame(&mut target, &mut app);
    assert!(present(&ctx, &format!("第 2 / {pages} 页")));
    assert!(present(
        &ctx,
        &format!(
            "本页 {}–{}",
            page_size + 1,
            (page_size * 2).min(products.len())
        )
    ));
    assert!(!present(&ctx, &product_label));
    click(&mut ctx, &mut target, &mut app, "上一页");
    ctx.frame(&mut target, &mut app);
    click(&mut ctx, &mut target, &mut app, "跳到页码");
    ctx.input.text.push('2');
    ctx.frame(&mut target, &mut app);
    click(&mut ctx, &mut target, &mut app, "跳转");
    ctx.frame(&mut target, &mut app);
    assert!(present(&ctx, &format!("第 2 / {pages} 页")));
    click(&mut ctx, &mut target, &mut app, "上一页");
    ctx.frame(&mut target, &mut app);
    if jp_cera {
        assert_eq!(products.len(), 31);
        assert_eq!((product.item, price), (2786930, 300));
        assert!(present(&ctx, "装扮分组 · 轮盘"));
        assert!(present(&ctx, "装扮分组 · 道具"));
        click(&mut ctx, &mut target, &mut app, "武器装扮职业");
        click(&mut ctx, &mut target, &mut app, "鬼剑士（男）／黑暗武士");
        ctx.frame(&mut target, &mut app);
        assert!(present(&ctx, "第 1 / 1 页"));
        assert!(present(&ctx, "6 / 31 件商品"));
        assert!(present(&ctx, "商品图标"));
    }
    click(&mut ctx, &mut target, &mut app, &product_label);
    ctx.frame(&mut target, &mut app);
    assert!(present(&ctx, &format!("商品 {}", product.id)));
    ctx.input.pointer = None;
    ctx.frame(&mut target, &mut app);
    let bounds = ctx
        .accessibility()
        .nodes
        .iter()
        .find_map(|(_, node)| {
            (node.label() == Some(&product_label))
                .then(|| node.bounds())
                .flatten()
        })
        .unwrap();
    let shot = target.snapshot();
    let pixel = |x: f64, y: f64| shot.pixels[y as usize * shot.width as usize + x as usize];
    let y = (bounds.y0 + bounds.y1) / 2.0;
    assert_ne!(
        pixel(bounds.x0 + 12.0, y),
        pixel(bounds.x0 - 3.0, y),
        "{layout}: selected card did not paint"
    );
    if let Some(output) = &output {
        screenshot(&mut target, output.join(filename));
        let mut narrow = Offscreen::new(960.0, 620.0, 1.0).unwrap();
        let mut narrow_ctx = Context::new(app.current_cpui_theme());
        narrow_ctx.set_text_scale(TextScale::Fixed(1.5));
        narrow_ctx.frame(&mut narrow, &mut app);
        narrow_ctx.frame(&mut narrow, &mut app);
        screenshot(
            &mut narrow,
            output.join(format!("client-{}-shop-large-text.png", case + 1)),
        );
        assert!(
            present(&narrow_ctx, layout),
            "client {} at 150%: {layout}",
            case + 1
        );
        let layout_picker = narrow_ctx
            .accessibility()
            .nodes
            .iter()
            .find_map(|(_, node)| {
                (node.label() == Some("商城界面布局"))
                    .then(|| node.bounds())
                    .flatten()
            })
            .expect("layout picker at 150%");
        assert!(
            layout_picker.x1 <= 960.0,
            "layout picker is clipped: {layout_picker:?}"
        );
        ctx.frame(&mut target, &mut app);
    }
    click(&mut ctx, &mut target, &mut app, "点券价格");
    ctx.input.text.push('1');
    ctx.frame(&mut target, &mut app);
    click(&mut ctx, &mut target, &mut app, "应用修改");
    let shared = app.session.source_clone().unwrap();
    let edited = Document::load(&shared.read().unwrap(), &entry.path, View::CashShop).unwrap();
    let Detail::CashShop(edited_shop) = &edited.detail else {
        unreachable!()
    };
    assert_eq!(
        edited_shop.sections[section].products.as_ref().unwrap()[row].price,
        Some(price * 10 + 1)
    );
    let appended_id = edited_shop.next_listing_id().unwrap();
    ctx.frame(&mut target, &mut app);
    click(&mut ctx, &mut target, &mut app, "按模板上架");
    ctx.frame(&mut target, &mut app);
    click(&mut ctx, &mut target, &mut app, "确认上架");
    let appended = Document::load(&shared.read().unwrap(), &entry.path, View::CashShop).unwrap();
    let Detail::CashShop(appended) = appended.detail else {
        unreachable!()
    };
    assert_eq!(
        appended.sections[section]
            .products
            .as_ref()
            .unwrap()
            .last()
            .unwrap()
            .id,
        appended_id
    );
    ctx.frame(&mut target, &mut app);
    let appended_page = products.len() / page_size + 1;
    let appended_pages = (products.len() + 1).div_ceil(page_size);
    assert!(present(
        &ctx,
        &format!("第 {appended_page} / {appended_pages} 页")
    ));
    assert!(present(&ctx, &format!("商品 {appended_id}")));
    if jp_cera {
        let load = || Document::load(&shared.read().unwrap(), &entry.path, View::CashShop).unwrap();
        let original = appended.buttons.as_ref().unwrap().order.clone();
        assert!(original.iter().any(|id| id == "mileage"));
        assert!(present(&ctx, "配置顶部按钮"));
        assert!(present(&ctx, "Hot & New"));
        click(&mut ctx, &mut target, &mut app, "配置顶部按钮");
        assert!(present(&ctx, "顶部按钮顺序"));
        let mut updated = original.clone();
        updated.retain(|id| id != "mileage");
        updated.swap(0, 1);
        app.session
            .apply_cash_edit(&load(), &CashEdit::Buttons(updated.clone()))
            .unwrap();
        let changed = load();
        let Detail::CashShop(shop) = &changed.detail else {
            unreachable!()
        };
        assert_eq!(shop.buttons.as_ref().unwrap().order, updated);
        app.session
            .apply_cash_edit(&changed, &CashEdit::Buttons(original.clone()))
            .unwrap();
        let Detail::CashShop(shop) = load().detail else {
            unreachable!()
        };
        assert_eq!(shop.buttons.as_ref().unwrap().order, original);
    }
    let dest = std::env::temp_dir().join(format!(
        "arad-forge-cash-shop-{}-{case}.pvf",
        std::process::id()
    ));
    let before_save = shared.read().unwrap().read_file(&entry.path);
    shared
        .write()
        .unwrap()
        .save(&dest, &std::sync::atomic::AtomicU32::new(0))
        .unwrap();
    let reopened = Source::open(&dest, EncodingChoice::Auto).unwrap();
    assert_eq!(reopened.read_file(&entry.path), before_save);
    assert_eq!(reopened.verify().bad_count, 0);
    drop(reopened);
    std::fs::remove_file(dest).unwrap();
    println!(
        "Client {} {layout}: {} [{}], {} products, {} sections, {} button rules, verified price edit and listing",
        case + 1,
        entry.path,
        category.tag,
        products.len(),
        shop.sections.len(),
        shop.rules.len(),
    );
}

#[test]
fn offscreen_cash_shop_edits_pvf_buttons_in_the_legacy_preview() {
    let mut target = Offscreen::new(1320.0, 960.0, 1.0).unwrap();
    let mut app = AradForgeApp::with_prefs(UserPrefs::default());
    app.load_source_sync(crate::cash_shop::fixture());
    let mut ctx = Context::new(app.current_cpui_theme());
    ctx.frame(&mut target, &mut app);
    open_shop(&mut ctx, &mut target, &mut app, "newcashshop.etc");

    click(&mut ctx, &mut target, &mut app, "商城界面布局");
    click(&mut ctx, &mut target, &mut app, "初版六格货架");
    ctx.frame(&mut target, &mut app);
    assert!(present(&ctx, "第 1 / 1 页"));
    click(&mut ctx, &mut target, &mut app, "配置顶部按钮");
    ctx.frame(&mut target, &mut app);
    click(&mut ctx, &mut target, &mut app, "顶部按钮顺序");
    ctx.input.text.push_str(" exit");
    ctx.frame(&mut target, &mut app);
    click(&mut ctx, &mut target, &mut app, "保存按钮配置");

    let shared = app.session.source_clone().unwrap();
    let doc = Document::load(
        &shared.read().unwrap(),
        "etc/newcashshop.etc",
        View::CashShop,
    )
    .unwrap();
    let Detail::CashShop(shop) = doc.detail else {
        unreachable!()
    };
    assert_eq!(shop.buttons.unwrap().order, ["item", "exit"]);
}

#[test]
fn offscreen_cash_shop_adds_batch_and_brings_new_page_into_view() {
    let mut target = Offscreen::new(1440.0, 960.0, 1.0).unwrap();
    let mut app = AradForgeApp::with_prefs(UserPrefs::default());
    app.load_source_sync(crate::cash_shop::fixture());
    let mut ctx = Context::new(app.current_cpui_theme());
    ctx.frame(&mut target, &mut app);
    open_shop(&mut ctx, &mut target, &mut app, "arad_cashshop.shp");

    click(&mut ctx, &mut target, &mut app, "搜索商城商品");
    ctx.input.text.push_str("无对应商品");
    ctx.frame(&mut target, &mut app);
    assert!(present(&ctx, "没有匹配的商品"));
    click(&mut ctx, &mut target, &mut app, "批量上架礼盒");
    ctx.frame(&mut target, &mut app);
    click(&mut ctx, &mut target, &mut app, "礼盒物品 ID 列表");
    ctx.input.text.push_str("211，212 213\n214\n215");
    ctx.frame(&mut target, &mut app);
    assert!(present(&ctx, "新增 5 件 · 分类预览 1 → 1 页"));
    click(&mut ctx, &mut target, &mut app, "确认批量上架");
    ctx.frame(&mut target, &mut app);
    assert!(present(&ctx, "共 6 件商品"));
    assert!(present(&ctx, "商品 1003"));

    click(&mut ctx, &mut target, &mut app, "新增商品");
    ctx.frame(&mut target, &mut app);
    click(&mut ctx, &mut target, &mut app, "新增物品 ID");
    ctx.input.text.push_str("203");
    ctx.frame(&mut target, &mut app);
    assert!(present(&ctx, "新增 1 件 · 分类预览 1 → 2 页"));
    click(&mut ctx, &mut target, &mut app, "确认新增");
    ctx.frame(&mut target, &mut app);
    assert!(present(&ctx, "第 2 / 2 页"));
    assert!(present(&ctx, "商品 1008"));
    assert!(present(&ctx, "1008 · 扩展券 · 物品 203 · 250 点券"));
    if let Some(output) = std::env::var_os("ARAD_FORGE_CASH_NPK_OUTPUT") {
        screenshot(
            &mut target,
            std::path::PathBuf::from(output).join("cash-shop-added-page.png"),
        );
    }
}

#[test]
fn offscreen_cash_shop_filters_and_edits_products() {
    let mut target = Offscreen::new(1320.0, 960.0, 1.0).unwrap();
    let mut app = AradForgeApp::with_prefs(UserPrefs::default());
    app.load_source_sync(crate::cash_shop::fixture());
    let mut ctx = Context::new(app.current_cpui_theme());
    ctx.frame(&mut target, &mut app);
    open_shop(&mut ctx, &mut target, &mut app, "arad_cashshop.shp");
    assert!(present(&ctx, "独立商城 SHP"));
    click(&mut ctx, &mut target, &mut app, "商城分类");
    click(&mut ctx, &mut target, &mut app, "2 · sell item · 组 2 (1)");
    click(&mut ctx, &mut target, &mut app, "搜索商城商品");
    ctx.input.text.push_str("1002");
    ctx.frame(&mut target, &mut app);
    assert!(present(&ctx, "1002 · 扩展券 · 物品 203 · 400 点券"));
    click(&mut ctx, &mut target, &mut app, "点券价格");
    ctx.input.text.push('1');
    ctx.frame(&mut target, &mut app);
    assert!(
        !present(&ctx, "400"),
        "price input did not receive text: {:?}",
        ctx.accessibility()
            .nodes
            .iter()
            .filter(|(_, node)| matches!(node.label(), Some("点券价格" | "应用修改")))
            .map(|(_, node)| (node.label(), node.value(), node.bounds()))
            .collect::<Vec<_>>(),
    );
    click(&mut ctx, &mut target, &mut app, "应用修改");
    ctx.frame(&mut target, &mut app);
    let source = app.session.source_clone().unwrap();
    let doc = Document::load(
        &source.read().unwrap(),
        "cashshop/arad_cashshop.shp",
        View::CashShop,
    )
    .unwrap();
    let Detail::CashShop(shop) = doc.detail else {
        panic!("cash shop")
    };
    assert_eq!(
        shop.sections[0].products.as_ref().unwrap()[0].price,
        Some(250)
    );
    if let Some(out) = std::env::var_os("ARAD_FORGE_CASH_SHOP_SCREENSHOT") {
        screenshot(&mut target, out);
    }
    assert_eq!(
        shop.sections[1].products.as_ref().unwrap()[0].price,
        Some(4001)
    );
    click(&mut ctx, &mut target, &mut app, "按模板上架");
    ctx.frame(&mut target, &mut app);
    assert!(present(&ctx, "上架新商品"));
    click(&mut ctx, &mut target, &mut app, "确认上架");
    ctx.frame(&mut target, &mut app);
    assert!(present(&ctx, "商品 1003"));
    click(&mut ctx, &mut target, &mut app, "替换物品");
    ctx.frame(&mut target, &mut app);
    click(&mut ctx, &mut target, &mut app, "新物品 ID");
    ctx.input.text.push_str("202");
    ctx.frame(&mut target, &mut app);
    click(&mut ctx, &mut target, &mut app, "确认替换");
    let replaced = Document::load(
        &source.read().unwrap(),
        "cashshop/arad_cashshop.shp",
        View::CashShop,
    )
    .unwrap();
    let Detail::CashShop(shop) = replaced.detail else {
        unreachable!()
    };
    let rows = shop.sections[1].products.as_ref().unwrap();
    assert_eq!(
        (
            rows[1].id,
            rows[1].item,
            rows[1].name.as_str(),
            rows[1].price
        ),
        (1003, 202, "复活币", Some(4001))
    );
}

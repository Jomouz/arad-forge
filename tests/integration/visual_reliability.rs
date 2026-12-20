// SPDX-License-Identifier: GPL-3.0-only
use std::time::{Duration, Instant};

use arad_forge::{
    core::{
        archive::Source,
        game_data::{CashRuleKind, Detail, Document, DropEdit, View},
    },
    service::UserPrefs,
    ui::AradForgeApp,
};
use cpui::{App, Context, Key, Offscreen, TextScale, Theme, Window};

struct Workbench {
    app: AradForgeApp,
    ctx: Context,
    target: Offscreen,
}

impl Workbench {
    fn open(source: Source, ready: &str) -> Self {
        let mut app = AradForgeApp::with_prefs(UserPrefs::default());
        app.load_source_sync(source);
        let mut view = Self {
            ctx: Context::new(app.current_cpui_theme()),
            target: Offscreen::new(1440., 900., 1.).unwrap(),
            app,
        };
        view.frame();
        view.ctx.set_theme(Theme {
            motion: 0.,
            ..view.app.current_cpui_theme()
        });
        view.click("可视化");
        let until = Instant::now() + Duration::from_secs(90);
        while !view.has(ready) {
            assert!(Instant::now() < until, "missing {ready}");
            std::thread::sleep(Duration::from_millis(5));
            view.frame();
        }
        view
    }

    fn cash() -> Self {
        let mut view = Self::open(super::cash_shop::fixture(), "打开源脚本");
        view.click("商城");
        view.click("newcashshop.etc");
        view
    }

    fn drops() -> Self {
        let mut view = Self::open(super::game_data::fixture(), "杂货商  ·  supplies.shp");
        view.click("世界掉落");
        view.wait_for(|view| view.has("4 条物品记录"));
        view.click("编辑物品");
        view.input("物品权重", "28531");
        view
    }

    fn wait_for(&mut self, ready: impl Fn(&Self) -> bool) {
        let until = Instant::now() + Duration::from_secs(10);
        loop {
            self.frame();
            if ready(self) {
                return;
            }
            assert!(Instant::now() < until, "drop refresh timed out");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn frame(&mut self) {
        self.ctx.frame(&mut self.target, &mut self.app);
    }

    fn click(&mut self, label: &str) {
        self.frame();
        super::ui_cash_shop::click(&mut self.ctx, &mut self.target, &mut self.app, label);
        self.frame();
    }

    fn has(&self, label: &str) -> bool {
        self.ctx
            .accessibility()
            .nodes
            .iter()
            .any(|(_, node)| node.label() == Some(label) || node.value() == Some(label))
    }

    fn input(&mut self, label: &str, text: &str) {
        self.click(label);
        self.ctx.input.push_key(Key::SelectAll);
        self.frame();
        self.ctx.input.text.push_str(text);
        self.frame();
        assert!(self.has(text), "{label} did not receive {text}");
    }

    fn detail(&self, path: &str, view: View) -> Detail {
        let source = self.app.session.source_clone().unwrap();
        Document::load(&source.read().unwrap(), path, view)
            .unwrap()
            .detail
    }
}

#[test]
fn skill_draft_survives_group_file_and_page_changes_until_discarded() {
    let mut view = Workbench::open(super::game_data::fixture(), "杂货商  ·  supplies.shp");
    view.click("技能");
    view.input("学习等级", "87");
    view.click("战斗与进阶");
    view.click("学习条件");
    assert!(view.has("87"));
    view.click("连击  ·  5");
    assert!(!view.has("87"));
    view.input("学习等级", "12");
    view.click("应用修改");
    view.click("踢击  ·  4");
    view.click("物品图鉴");
    view.click("技能");
    assert!(view.has("87"));
    view.click("放弃修改");
    assert!(!view.has("87"));
    assert!(!view.has("草稿已保留"));
    assert_eq!(view.app.session.history.cursor, 1);
}

#[test]
fn world_drop_draft_survives_cancelled_quit() {
    let mut view = Workbench::drops();
    assert!(!view.app.close_requested(Window::MAIN));
    view.frame();
    view.frame();
    assert!(view.has("退出前要保存修改吗？"));
    view.ctx.input.push_key(Key::Escape);
    view.frame();
    view.frame();
    assert!(!view.has("退出前要保存修改吗？"));
    assert!(view.has("28531"));
    view.click("取消");
    assert_eq!(view.app.session.history.cursor, 0);
    assert!(view.app.close_requested(Window::MAIN));
}

#[test]
fn world_drop_draft_requires_the_original_table_after_refresh_and_undo() {
    let mut view = Workbench::drops();
    let source = view.app.session.source_clone().unwrap();
    let path = "etc/worlddrop.etc";
    let replace = |view: &mut Workbench, path: &str, id| {
        let doc = Document::load(&source.read().unwrap(), path, View::Drops).unwrap();
        view.app
            .session
            .apply_drop_edit(
                &doc,
                DropEdit::SetItem {
                    band: 0,
                    item: Some(0),
                    id,
                    weight: 601,
                },
            )
            .unwrap();
    };
    replace(&mut view, "etc/worlddropnetcafe.etc", 900);
    view.frame();
    assert!(view.has("28531"));
    replace(&mut view, path, 102);
    view.wait_for(|view| view.has("掉落表已变更或不可用，草稿仅供核对。"));
    view.click("应用修改");
    assert_eq!(view.app.session.history.cursor, 2);
    assert!(view.has("28531"));

    // Jump across both steps to force a full index and table rebuild.
    view.app.session.checkout_history(0).unwrap();
    view.wait_for(|view| {
        view.has("28531")
            && !view.has("正在核对掉落表，草稿已保留。")
            && !view.has("掉落表已变更或不可用，草稿仅供核对。")
    });
    view.click("应用修改");
    assert_eq!(view.app.session.history.cursor, 1);
    let Detail::Drops(table) = view.detail(path, View::Drops) else {
        unreachable!()
    };
    assert_eq!(table.bands[0].items[0], (101, 28531));
}

#[test]
fn cash_rule_keeps_numeric_input_until_explicit_apply() {
    let mut view = Workbench::cash();
    let source = view.app.session.source_clone().unwrap();
    let bytes = || source.read().unwrap().read_file("etc/newcashshop.etc");
    let original = bytes();
    view.input("期限代码", "38");
    view.click("禁止赠送");
    assert_eq!(view.app.session.history.cursor, 0);
    assert!(view.has("38"));
    assert!(view.has("期限代码：1 → 38　·　禁止赠送：否 → 是"));
    view.click("物品图鉴");
    view.click("商城");
    assert!(view.has("38"));
    // An invalid duration must not partially commit the rule or discard either input.
    view.click("应用修改");
    assert_eq!(view.app.session.history.cursor, 0);
    assert_eq!(bytes(), original);
    assert!(view.has("38"));
    view.input("期限代码", "3");
    assert!(view.has("期限代码：1 → 3　·　禁止赠送：否 → 是"));
    view.click("应用修改");
    assert_eq!(view.app.session.history.cursor, 1);
    assert!(!view.has("草稿已保留"));
    let Detail::CashShop(shop) = view.detail("etc/newcashshop.etc", View::CashShop) else {
        unreachable!()
    };
    let first = &shop.sections[0].products.as_ref().unwrap()[0];
    assert!(
        shop.rules
            .iter()
            .any(|rule| rule.kind == CashRuleKind::Gift && rule.blocks(first.id))
    );
    assert!(
        first
            .fields
            .iter()
            .any(|field| field.label == "期限代码" && field.value == "3")
    );
    view.app.session.checkout_history(0).unwrap();
    assert_eq!(bytes(), original);
}

#[test]
fn cash_form_conflict_survives_refresh_and_is_applicable_again_after_undo() {
    let mut view = Workbench::cash();
    view.input("期限代码", "3");
    view.click("禁止赠送");
    let source = view.app.session.source_clone().unwrap();
    let path = "etc/newcashshop.etc";
    let doc = Document::load(&source.read().unwrap(), path, View::CashShop).unwrap();
    let Detail::CashShop(shop) = &doc.detail else {
        unreachable!()
    };
    let field = &shop.sections[0].products.as_ref().unwrap()[0].fields[2];
    view.app
        .session
        .apply_visual_fields(&doc, &[(field, "2")], None)
        .unwrap();
    view.click("应用修改");
    assert_eq!(view.app.session.history.cursor, 1);
    assert!(view.has("期限代码：1 → 3　·　禁止赠送：否 → 是"));
    view.app.session.checkout_history(0).unwrap();
    view.click("应用修改");
    assert_eq!(view.app.session.history.cursor, 1);
    let Detail::CashShop(shop) = view.detail(path, View::CashShop) else {
        unreachable!()
    };
    let rows = shop.sections[0].products.as_ref().unwrap();
    assert_eq!(rows[0].fields[2].value, "3");
    assert_eq!(rows[1].fields[2].value, "2");
    let gift = shop
        .rules
        .iter()
        .find(|rule| rule.kind == CashRuleKind::Gift)
        .unwrap();
    assert!(gift.blocks(rows[0].id));
    assert!(!gift.blocks(rows[1].id));
}

#[test]
fn cash_rules_can_be_discarded_or_applied_together_without_numeric_edits() {
    let mut view = Workbench::cash();
    view.click("禁止赠送");
    assert!(view.has("禁止赠送：否 → 是"));
    view.click("放弃修改");
    assert!(!view.has("草稿已保留"));
    assert_eq!(view.app.session.history.cursor, 0);
    view.click("禁止赠送");
    view.click("禁止加入购物车");
    view.click("应用修改");
    assert_eq!(view.app.session.history.cursor, 1);
    let Detail::CashShop(shop) = view.detail("etc/newcashshop.etc", View::CashShop) else {
        unreachable!()
    };
    assert_eq!(shop.rules.len(), 2);
    assert!(shop.rules.iter().all(|rule| rule.blocks(7001)));
    view.click("禁止赠送");
    assert!(view.has("禁止赠送：是 → 否"));
    view.click("应用修改");
    let Detail::CashShop(shop) = view.detail("etc/newcashshop.etc", View::CashShop) else {
        unreachable!()
    };
    for rule in &shop.rules {
        assert_eq!(rule.blocks(7001), rule.kind == CashRuleKind::Cart);
    }
}

#[test]
fn npc_catalog_filters_scrolls_and_drops_at_the_absolute_shelf_slot() {
    use arad_forge::core::{
        archive::{classic::ClassicPack, crypto::CLASSIC_XOR_KEY},
        text::TextEncoding,
    };
    let path = "itemshop/supplies.shp";
    let script = format!(
        "[type] `[etc shop]`\n[sell item]\n101 {}102\n",
        "-1 ".repeat(207)
    );
    let source = Source::Classic(ClassicPack::from_memory_files(
        b"Script/".to_vec(),
        1,
        CLASSIC_XOR_KEY,
        TextEncoding::UTF8,
        &[
            (path, script.as_bytes()),
            ("equipment/equipment.lst", b"101 `coat.equ`\n102 `hat.equ`"),
            ("equipment/coat.equ", b"[name] `Coat`\n[rarity] 2"),
            ("equipment/hat.equ", b"[name] `Hat`\n[rarity] 1"),
            (
                "stackable/stackable.lst",
                b"201 `silver.stk`\n202 `gold.stk`\n203 `vial.stk`",
            ),
            (
                "stackable/silver.stk",
                b"[name] `Silver`\n[stackable type] `[material]` 1\n[rarity] 1",
            ),
            (
                "stackable/gold.stk",
                b"[name] `Gold`\n[stackable type] `[material]` 1\n[rarity] 2",
            ),
            (
                "stackable/vial.stk",
                b"[name] `Vial`\n[stackable type] `[waste]` 1\n[rarity] 2",
            ),
            ("stackable/unlisted.stk", b"[name] `Unlisted`"),
        ],
    ));
    let mut view = Workbench::open(source, "物品词典");
    view.frame();
    let center = |view: &Workbench, label: &str| {
        let b = view
            .ctx
            .accessibility()
            .nodes
            .iter()
            .find_map(|(_, n)| (n.label() == Some(label)).then(|| n.bounds()).flatten())
            .unwrap_or_else(|| panic!("missing {label}"));
        (((b.x0 + b.x1) * 0.5) as f32, ((b.y0 + b.y1) * 0.5) as f32)
    };
    let drag = |v: &mut Workbench, from, to| {
        v.ctx.input.pointer = Some(from);
        v.frame();
        v.ctx.input.down = true;
        v.ctx.input.pressed = true;
        v.frame();
        v.ctx.input.pointer = Some(to);
        v.frame();
        v.frame();
        v.ctx.input.down = false;
        v.ctx.input.released = true;
        v.frame();
        v.frame();
    };
    assert!(view.has("空格位 85") && !view.has("空格位 208"));
    let first = center(&view, "Coat  ·  101");
    let right = center(&view, "空格位 7");
    let pitch = (right.0 - first.0) / 6.;
    let thumb = (right.0 + pitch * 0.5 + 9., right.1 + 10.);
    drag(&mut view, thumb, (thumb.0, thumb.1 + pitch * 14.));
    assert!(view.has("空格位 208"), "scrollbar must reach the last row");
    view.ctx.input.pointer = Some(first);
    view.ctx.input.scroll = -3000.;
    view.frame();
    view.frame();
    assert!(view.has("空格位 2"));
    view.ctx.input.scroll = 3000.;
    view.frame();
    view.frame();
    assert!(view.has("空格位 208"));
    view.input("搜索物品词典", "goLD");
    assert!(view.has("202 · Gold") && !view.has("201 · Silver"));
    view.input("搜索物品词典", "203");
    assert!(view.has("203 · Vial") && !view.has("202 · Gold"));
    view.click("重置筛选");
    view.click("词典物品种类");
    view.click("材料");
    view.wait_for(|v| v.has("201 · Silver") && v.has("202 · Gold"));
    assert!(!view.has("203 · Vial") && !view.has("101 · Coat"));
    view.click("词典稀有度");
    view.click("2 · 稀有");
    assert!(view.has("202 · Gold") && !view.has("201 · Silver"));
    let from = center(&view, "202 · Gold");
    let to = center(&view, "空格位 208");
    drag(&mut view, from, to);
    let stock = |v: &Workbench| {
        let Detail::Shop(shop) = v.detail(path, View::Shop) else {
            unreachable!()
        };
        shop.tabs[0].slots.iter().map(|s| s.0).collect::<Vec<_>>()
    };
    assert_eq!(&stock(&view)[206..], &[-1, 202, 102]);
    assert_eq!(view.app.session.history.cursor, 1);
    assert!(view.has("202 · Gold") && !view.has("201 · Silver"));
    view.app.session.checkout_history(0).unwrap();
    view.frame();
    assert_eq!(&stock(&view)[206..], &[-1, -1, 102]);
    view.click("202 · Gold");
    view.click("Hat  ·  102");
    view.click("替换第 209 格");
    assert_eq!(&stock(&view)[206..], &[-1, -1, 202]);
}

#[test]
fn quest_sidebar_highlight_follows_navigation_without_pointer_hover() {
    let mut view = Workbench::open(super::game_data::quest_fixture(), "打开源脚本");
    view.click("任务");
    view.wait_for(|v| v.has("最低等级"));
    let colors = |view: &mut Workbench| {
        view.ctx.input.pointer = None;
        view.frame();
        let shot = view.target.snapshot();
        ["主线 · Start  ·  11", "每日 · Next  ·  12"].map(|label| {
            let row = view
                .ctx
                .accessibility()
                .nodes
                .iter()
                .filter(|(_, n)| n.label() == Some(label))
                .filter_map(|(_, n)| n.bounds())
                .min_by(|a, b| a.x0.total_cmp(&b.x0))
                .unwrap_or_else(|| panic!("missing {label}"));
            // Sample the empty left padding, not the label or scrollbar.
            let x = row.x0 as usize + 4;
            let y = ((row.y0 + row.y1) * 0.5) as usize;
            shot.pixels[y * shot.width as usize + x]
        })
    };
    let [selected, normal] = colors(&mut view);
    assert_ne!(selected, normal);
    view.click("→ 后续 每日 · Next  ·  12");
    view.wait_for(|v| v.has("掉落概率 %"));
    assert_eq!(colors(&mut view), [normal, selected]);
    view.click("返回上一个条目");
    view.wait_for(|v| v.has("最低等级"));
    assert_eq!(colors(&mut view), [selected, normal]);
}

#[test]
fn quest_links_and_usage_results_return_to_the_selected_record() {
    let mut view = Workbench::open(super::game_data::quest_fixture(), "打开源脚本");
    view.click("任务");
    view.wait_for(|v| v.has("最低等级"));
    view.click("→ 后续 每日 · Next  ·  12");
    view.wait_for(|v| v.has("掉落概率 %"));
    view.click("返回上一个条目");
    view.click("前进到下一个条目");
    view.wait_for(|v| v.has("掉落概率 %"));
    view.click("返回上一个条目");
    view.click("任务需求 · Silver");
    view.click("查找引用");
    view.wait_for(|v| v.has("first.qst") && v.has("next.qst") && v.has("兑换材料"));
    assert!(!view.has("extra.qst"));
    view.click("next.qst");
    view.wait_for(|v| v.has("掉落概率 %"));
    view.click("返回上一个条目");
    assert!(view.has("收起引用"));
}

#[test]
fn npc_catalog_multiselect_appends_and_removes_as_two_steps() {
    let mut view = Workbench::open(super::game_data::quest_fixture(), "打开源脚本");
    assert!(view.has("未注册 1"));
    view.click("101 · Silver");
    view.ctx.input.command = true;
    view.click("102 · Gold");
    view.ctx.input.command = false;
    view.click("批量上架 2 件");
    assert_eq!(view.app.session.history.cursor, 1);
    view.click("Silver  ·  101");
    view.ctx.input.shift = true;
    view.click("Gold  ·  102");
    view.ctx.input.shift = false;
    view.click("批量移除 2 件");
    assert_eq!(view.app.session.history.cursor, 2);
    let Detail::Shop(shop) = view.detail("itemshop/test.shp", View::Shop) else {
        panic!()
    };
    assert_eq!(
        shop.tabs[0].slots.iter().map(|s| s.0).collect::<Vec<_>>(),
        [-1, -1, -1, 777, 101, 102]
    );
}

#[test]
fn npc_catalog_appends_only_at_the_end_of_a_compact_page() {
    let mut view = Workbench::open(super::game_data::fixture(), "杂货商  ·  supplies.shp");
    view.click("杂货商  ·  supplies.shp");
    view.target = Offscreen::new(960., 680., 1.).unwrap();
    view.frame();
    view.click("102 · Blade");
    view.click("空格位 3");
    assert!(!view.has("放入第 3 格"));
    assert_eq!(view.app.session.history.cursor, 0);
    view.click("空格位 2");
    view.click("放入第 2 格");
    let Detail::Shop(shop) = view.detail("itemshop/supplies.shp", View::Shop) else {
        unreachable!()
    };
    assert_eq!(
        shop.tabs[0].slots.iter().map(|s| s.0).collect::<Vec<_>>(),
        [900, 102]
    );
    assert_eq!(shop.tabs[1].slots[0].0, 101);
    assert_eq!(view.app.session.history.cursor, 1);
}

#[test]
fn npc_unknown_id_needs_a_deliberate_override() {
    let mut view = Workbench::open(super::game_data::fixture(), "杂货商  ·  supplies.shp");
    view.click("杂货商  ·  supplies.shp");
    view.click("更换商品");
    view.input("搜索物品名称或输入 ID", "999999");
    view.ctx.input.push_key(Key::Enter);
    view.frame();
    assert_eq!(view.app.session.history.cursor, 0);
    let slot = |view: &Workbench| {
        let Detail::Shop(shop) = view.detail("itemshop/supplies.shp", View::Shop) else {
            unreachable!()
        };
        shop.tabs[0].slots[0].0
    };
    assert_eq!(slot(&view), 900);
    view.click("仍然使用物品 ID 999999");
    assert_eq!(slot(&view), 999999);
    assert_eq!(view.app.session.history.cursor, 1);
}

#[test]
fn large_text_reveals_cash_add_and_keeps_the_apply_bar_visible() {
    let mut view = Workbench::cash();
    view.input("期限代码", "3");
    view.click("禁止赠送");
    view.target = Offscreen::new(960., 620., 1.).unwrap();
    view.ctx.set_text_scale(TextScale::Fixed(1.5));
    view.frame();
    let visible = |view: &Workbench, label: &str| {
        let bounds = view
            .ctx
            .accessibility()
            .nodes
            .iter()
            .find_map(|(_, n)| (n.label() == Some(label)).then(|| n.bounds()).flatten())
            .unwrap_or_else(|| panic!("missing {label}"));
        assert!(
            bounds.x0 >= 0. && bounds.x1 <= 960. && bounds.y0 >= 125. && bounds.y1 <= 580.,
            "{label}: {bounds:?}"
        );
    };
    visible(&view, "应用修改");
    visible(&view, "放弃修改");
    view.click("放弃修改");
    view.click("新增商品");
    visible(&view, "新增物品 ID");
    visible(&view, "确认新增");
    view.input("新增物品 ID", "801");
    view.click("物品图鉴");
    view.click("商城");
    assert!(view.has("801"));
    view.click("取消新增");
    assert!(!view.has("草稿已保留"));
    assert_eq!(view.app.session.history.cursor, 0);
}

#[test]
fn npc_ctrl_deselect_last_clears_the_target_and_delete_is_inert() {
    let mut view = Workbench::open(super::game_data::quest_fixture(), "打开源脚本");
    view.click("102 · Gold");
    view.click("Silver  ·  101");
    assert!(view.has("移除商品"));
    view.ctx.input.command = true;
    view.click("Gold  ·  102");
    assert!(view.has("批量移除 2 件"));
    view.click("Silver  ·  101");
    view.click("Gold  ·  102");
    view.ctx.input.command = false;
    view.ctx.input.pointer = None;
    view.frame();
    assert!(!view.has("移除商品"));
    assert!(view.has("未选择货架格位"));
    view.ctx.input.push_key(Key::Delete);
    view.frame();
    assert_eq!(view.app.session.history.cursor, 0);
    view.click("Silver  ·  101");
    assert!(view.has("移除商品"));
    assert!(!view.has("未选择货架格位"));
}

#[test]
fn quest_editors_quick_actions_and_script_visual_roundtrip() {
    use arad_forge::core::game_data::{ConditionKind, QuestConditionData, RewardItem};

    let mut view = Workbench::open(super::game_data::quest_fixture(), "打开源脚本");
    view.click("任务");
    view.wait_for(|v| v.has("最低等级"));

    // 1. Open condition editor modal, change seeking count 102 -> 3, apply
    view.click("编辑完成条件");
    view.wait_for(|v| v.has("编辑任务完成条件"));
    view.input("收集数量", "3");
    view.click("确认修改");
    assert_eq!(view.app.session.history.cursor, 1);
    let Detail::Quest(q) = view.detail("quest/first.qst", View::Quest) else {
        unreachable!()
    };
    match &q.condition.data {
        QuestConditionData::Seeking(goals) => assert_eq!(goals[0].count, 3),
        other => panic!("unexpected condition {other:?}"),
    }

    // 2. Open reward editor modal, set gold to 9999, apply
    view.click("编辑完成奖励");
    view.wait_for(|v| v.has("编辑任务完成奖励"));
    view.input("金币奖励", "9999");
    view.click("确认修改");
    assert_eq!(view.app.session.history.cursor, 2);
    let Detail::Quest(q) = view.detail("quest/first.qst", View::Quest) else {
        unreachable!()
    };
    assert!(q.rewards.fixed.contains(&RewardItem::Gold(9999)));

    // 3. One-click "设为对话完成"
    view.click("设为对话完成");
    assert_eq!(view.app.session.history.cursor, 3);
    let Detail::Quest(q) = view.detail("quest/first.qst", View::Quest) else {
        unreachable!()
    };
    assert_eq!(q.condition.kind, ConditionKind::MeetNpc);

    // 4. Navigate to next quest, test one-click "掉落 100%" and "清空前置"
    view.click("→ 后续 每日 · Next  ·  12");
    view.wait_for(|v| v.has("掉落概率 %"));
    view.click("掉落 100%");
    assert_eq!(view.app.session.history.cursor, 4);
    let Detail::Quest(q) = view.detail("quest/next.qst", View::Quest) else {
        unreachable!()
    };
    assert_eq!(q.drops[0].rate, 100);
    view.click("清空前置");
    assert_eq!(view.app.session.history.cursor, 5);
    let Detail::Quest(q) = view.detail("quest/next.qst", View::Quest) else {
        unreachable!()
    };
    assert!(q.prerequisites.is_empty());

    // 5. Jump from Visual -> Script ("打开源脚本") -> back to exact quest via "可视化编辑"
    view.click("打开源脚本");
    view.wait_for(|v| v.has("可视化编辑"));
    view.click("可视化编辑");
    view.wait_for(|v| v.has("每日 · Next  ·  12") && v.has("掉落概率 %"));

    // 6. Undo back to revision 0
    view.app.session.checkout_history(0).unwrap();
    let Detail::Quest(q) = view.detail("quest/first.qst", View::Quest) else {
        unreachable!()
    };
    assert_eq!(q.condition.kind, ConditionKind::Seeking);
}

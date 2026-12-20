// SPDX-License-Identifier: GPL-3.0-only
//! Rich structured Item Codex detail view.

use std::collections::BTreeMap;

use cpui::{Color, IconName, Scrollbar, Ui};

use super::{Action, GameDataUi, item_label, preview_bitmap};
use crate::core::game_data::{
    AvatarOption, EnchantEntry, GameIndex, Item, SkillEffect, UseEffectLink, job_label, part_label,
    rarity_name, rarity_short, subtype_label,
};
use crate::service::WorkspaceSession;
use crate::ui::views::explorer::item_rarity_color;

impl GameDataUi {
    pub(super) fn item_detail(
        &mut self,
        ui: &mut Ui<'_>,
        session: &mut WorkspaceSession,
        index: &GameIndex,
        item: &Item,
    ) -> Option<Action> {
        let mut action: Option<Action> = None;
        let path = self.location.path.clone();
        let entry = index.item_by_path(&path);
        let item_id = entry.and_then(|e| e.id);
        let listed = entry.is_none_or(|e| e.listed);
        let rarity_color = item.rarity.and_then(|r| item_rarity_color(r, self.dark));

        ui.column().w_fill().max_w(980).gap(12).children(|ui| {
            // ---- 1. Hero Card ----
            ui.column()
                .w_fill()
                .p(12)
                .gap(8)
                .rounded_md()
                .bg_surface()
                .children(|ui| {
                    ui.row().w_fill().items_center().gap(12).children(|ui| {
                        if let Some(bitmap) = item
                            .icon
                            .as_ref()
                            .and_then(|icon| self.bitmap(session, icon))
                        {
                            preview_bitmap(ui, &bitmap, 44.0, "物品图标");
                        }
                        if let Some(mark) = item
                            .icon_mark
                            .as_ref()
                            .and_then(|icon| self.bitmap(session, icon))
                        {
                            preview_bitmap(ui, &mark, 26.0, "角标图像");
                        }
                        ui.column().w_fill().min_w(0).gap(3).children(|ui| {
                            {
                                let heading = ui.heading(&item.name);
                                if let Some(color) = rarity_color {
                                    heading.text_color(color);
                                }
                            }
                            ui.flow().w_fill().items_center().gap(8).children(|ui| {
                                if let Some(id) = item_id {
                                    ui.text(format!("ID {id}")).mono().text_sm().muted();
                                    if ui
                                        .button("复制 ID")
                                        .icon(IconName::Copy)
                                        .icon_only()
                                        .small()
                                        .ghost()
                                        .tooltip(format!("复制物品编号 {id}"))
                                        .clicked()
                                    {
                                        ui.copy_text(id.to_string());
                                        ui.toast(format!("已复制物品 ID {id}"));
                                    }
                                } else {
                                    ui.text("未登记编号").text_sm().muted();
                                }
                                ui.text(&path).text_sm().muted().truncate().tooltip(&path);
                            });
                            if let Some(alias) = &item.name2 {
                                ui.text(format!("别名 · {alias}"))
                                    .text_sm()
                                    .muted()
                                    .truncate()
                                    .tooltip(alias);
                            }
                        });
                    });

                    // Metadata chip strip
                    ui.flow().w_fill().items_center().gap(6).children(|ui| {
                        ui.badge(item.kind.label());
                        if !item.part.is_empty() {
                            let p = part_label(item.part);
                            if !p.is_empty() {
                                ui.badge(p);
                            }
                        }
                        if !item.subtype.is_empty() {
                            let s = subtype_label(item.subtype);
                            if !s.is_empty() {
                                ui.badge(s);
                            }
                        }
                        if !item.jobs.is_empty() {
                            let job_text = if item.jobs.len() <= 2 {
                                item.jobs.join(" / ")
                            } else {
                                format!("{} 等 {} 职业", item.jobs[0], item.jobs.len())
                            };
                            ui.badge(job_text);
                        }
                        if let Some(lv) = item.level {
                            ui.badge(format!("Lv.{lv}"));
                        }
                        if let Some(r) = item.rarity {
                            let label = format!("{r} · {}", rarity_name(r, item.is_avatar));
                            if let Some(c) = rarity_color {
                                let mut theme = ui.theme();
                                theme.foreground = c;
                                ui.with_theme(theme, |ui| {
                                    ui.badge(&label);
                                });
                            } else {
                                ui.badge(label);
                            }
                        }
                        if let Some(attach) = &item.attach_type {
                            ui.badge(attach);
                        }
                        if let Some(dur) = item.durability {
                            ui.badge(format!("耐久 {dur}"));
                        }
                        if let Some(limit) = item.stack_limit
                            && limit > 1
                        {
                            ui.badge(format!("堆叠 {limit}"));
                        }
                        if let Some(ae) = item.anti_evil {
                            ui.badge(format!("抗魔 {ae:+}"));
                        }
                        if item.enable_dye {
                            ui.badge("可染色");
                        }
                        if item.possible_kiri_protect {
                            ui.badge("支持保护券");
                        }
                        if item.random_option {
                            ui.badge("魔法封印");
                        }
                        if !listed {
                            let warn = ui.theme().warning;
                            ui.text("未在 lst 启用").text_sm().text_color(warn);
                        }
                    });

                    if item.partial_tail {
                        let warning = ui.theme().warning;
                        ui.text("末尾有额外对齐字节，仅预览完整字段（只读）")
                            .text_sm()
                            .text_color(warning);
                    }
                });

            // ---- 2. Secondary numeric strip (grade/weight/price/repair/cooltime) ----
            let mut meta_pairs: Vec<(&str, String)> = Vec::new();
            if let Some(grade) = item.grade {
                meta_pairs.push(("掉落等级", grade.to_string()));
            }
            if let Some(weight) = item.weight {
                meta_pairs.push(("重量", format_weight(weight)));
            }
            if let Some(price) = item.price {
                meta_pairs.push(("价格", format!("{price} 金币")));
            }
            if let Some(repair) = item.repair_price {
                meta_pairs.push(("修理费", format!("{repair}")));
            }
            if let Some(val) = item.value {
                meta_pairs.push(("回收价格", val.to_string()));
            }
            if let Some(cd) = item.cool_time {
                meta_pairs.push(("冷却时间", format_millis(cd)));
            }
            if let Some(rate) = item.creation_rate {
                meta_pairs.push(("生成权重", rate.to_string()));
            }
            if let Some(rank) = item.minimum_rank {
                meta_pairs.push(("决斗段位", format!("≥ {rank}")));
            }
            if let Some(mk) = item.minimum_itemmaking_level {
                meta_pairs.push(("制作等级", format!("Lv.{mk}")));
            }
            if let Some(world) = &item.usable_world {
                meta_pairs.push(("适用区域", world.clone()));
            }
            if let Some(days) = item.usable_period {
                meta_pairs.push(("使用期限", format!("{days} 天")));
            }
            if let Some(exp) = &item.expiration_date {
                meta_pairs.push(("到期时间", exp.clone()));
            }
            if let Some(cash) = item.cash_price {
                meta_pairs.push(("点券价", format!("{cash}")));
            }
            if let Some(raw) = &item.stackable_type_raw {
                meta_pairs.push(("类型标签", format!("[{raw}]")));
            } else if let Some(raw) = &item.equipment_type_raw {
                meta_pairs.push(("装备标签", format!("[{raw}]")));
            }
            if !meta_pairs.is_empty() {
                ui.flow().w_fill().items_center().gap(14).children(|ui| {
                    for (k, v) in &meta_pairs {
                        ui.row().items_center().gap(4).children(|ui| {
                            ui.text(*k).text_sm().muted();
                            ui.text(v).text_sm().mono();
                        });
                    }
                });
            }

            // ---- 3. Base Combat Stats (+ PvP overrides) ----
            if !item.stats.is_empty() || !item.pvp_stats.is_empty() {
                section_card(ui, "基础属性", |ui| {
                    if !item.stats.is_empty() {
                        ui.flow().w_fill().gap(8).children(|ui| {
                            let tile_bg = ui.theme().background;
                            for stat in &item.stats {
                                ui.column()
                                    .min_w(168)
                                    .p(6)
                                    .rounded_sm()
                                    .bg(tile_bg)
                                    .children(|ui| {
                                        ui.text(stat).text_sm();
                                    });
                            }
                        });
                    }
                    if !item.pvp_stats.is_empty() {
                        ui.text("决斗场属性调整").text_sm().muted();
                        ui.flow().w_fill().gap(6).children(|ui| {
                            for stat in &item.pvp_stats {
                                ui.badge(stat);
                            }
                        });
                    }
                });
            }

            // ---- 4. Monster Card Showcase (Artwork + Enchant Stats + Slots + Monster Link) ----
            if let Some(card) = &item.monster_card {
                let monster_label = card.monster_id.map(|mid| {
                    let name = self.resolve_monster_name(ui, session, index, mid);
                    format!("{name} (#{mid})")
                });
                let title = match &monster_label {
                    Some(m) => format!("怪物卡片 · {m}"),
                    None => "怪物卡片".into(),
                };
                section_card(ui, &title, |ui| {
                    ui.row().w_fill().items_start().gap(12).children(|ui| {
                        if let Some(icon) = &card.image
                            && let Some(bmp) = self.bitmap(session, icon)
                        {
                            preview_bitmap(ui, &bmp, 148.0, "怪物卡面");
                        }
                        ui.column().w_fill().min_w(0).gap(6).children(|ui| {
                            if !card.slots.is_empty() {
                                ui.text("可附魔部位").text_sm().muted();
                                ui.flow().w_fill().gap(6).children(|ui| {
                                    for slot in &card.slots {
                                        ui.badge(slot);
                                    }
                                });
                            }
                            if !item.enchant_entries.is_empty() {
                                ui.text("附魔属性").text_sm().muted();
                                if let Some(next) =
                                    render_enchant_entries(ui, index, &item.enchant_entries)
                                {
                                    action = Some(next);
                                }
                            }
                            if let Some(mid) = card.monster_id
                                && let Some(mob_path) = index.monsters.get(&mid)
                                && ui
                                    .button("打开怪物脚本")
                                    .icon(IconName::FileCode)
                                    .small()
                                    .ghost()
                                    .tooltip(mob_path)
                                    .clicked()
                            {
                                action = Some(Action::Source(mob_path.clone()));
                            }
                        });
                    });
                });
            } else if !item.enchant_entries.is_empty() || !item.emblem_sockets.is_empty() {
                // ---- 4b. Emblem / Other Enchant Section ----
                section_card(ui, "附魔 / 徽章词条", |ui| {
                    if !item.emblem_sockets.is_empty() {
                        ui.flow().w_fill().items_center().gap(6).children(|ui| {
                            ui.text("可镶嵌孔位").text_sm().muted();
                            for sock in &item.emblem_sockets {
                                ui.badge(sock);
                            }
                        });
                    }
                    if let Some(next) = render_enchant_entries(ui, index, &item.enchant_entries) {
                        action = Some(next);
                    }
                });
            }

            // ---- 5. Enchant Bead Linked Monster Card ([monster card id]) ----
            if let Some(card_id) = item.monster_card_id {
                if self
                    .linked_item_cache
                    .as_ref()
                    .is_none_or(|(cached_id, _)| *cached_id != card_id)
                {
                    match load_linked_item(session, index, card_id) {
                        LinkedLoad::Ready(loaded) => {
                            self.linked_item_cache = Some((card_id, loaded));
                        }
                        LinkedLoad::Busy => {
                            ui.request_repaint_after(std::time::Duration::from_millis(50));
                        }
                    }
                }
                let linked_card = self
                    .linked_item_cache
                    .as_ref()
                    .and_then(|(_, item)| item.as_deref());
                let mut toggle_expand = false;
                section_card(ui, "附魔宝珠属性", |ui| {
                    ui.row().w_fill().items_center().gap(6).children(|ui| {
                        ui.text("对应卡片").text_sm().muted();
                        if let Some(next) = item_link_colored(ui, index, card_id, self.dark) {
                            action = Some(next);
                        }
                    });
                    if let Some(card_item) = linked_card {
                        if let Some(mc) = &card_item.monster_card
                            && !mc.slots.is_empty()
                        {
                            ui.flow().w_fill().items_center().gap(6).children(|ui| {
                                ui.text("可附魔部位").text_sm().muted();
                                for slot in &mc.slots {
                                    ui.badge(slot);
                                }
                            });
                        }
                        if !card_item.enchant_entries.is_empty() {
                            ui.text("附魔属性").text_sm().muted();
                            if let Some(next) =
                                render_enchant_entries(ui, index, &card_item.enchant_entries)
                            {
                                action = Some(next);
                            }
                        }
                    }
                    if !item.bead_target_items.is_empty() {
                        ui.text(format!(
                            "限定适用装备（{} 件）",
                            item.bead_target_items.len()
                        ))
                        .text_sm()
                        .muted();
                        let limit = if self.expanded_package {
                            item.bead_target_items.len()
                        } else {
                            16
                        };
                        ui.flow().w_fill().gap(6).children(|ui| {
                            for &tid in item.bead_target_items.iter().take(limit) {
                                if let Some(next) = item_link_colored(ui, index, tid, self.dark) {
                                    action = Some(next);
                                }
                            }
                        });
                        if item.bead_target_items.len() > 16 {
                            let label = if self.expanded_package {
                                "收起列表".to_owned()
                            } else {
                                format!("展开全部（共 {} 项）", item.bead_target_items.len())
                            };
                            if ui.button(&label).small().ghost().clicked() {
                                toggle_expand = true;
                            }
                        }
                    }
                });
                if toggle_expand {
                    self.expanded_package = !self.expanded_package;
                }
            }

            // ---- 5b. Equipment Exchange / Craft Materials ([need material] on .equ) ----
            if !item.exchange_materials.is_empty() {
                section_card(ui, "兑换 / 制作所需材料", |ui| {
                    for &(id, qty) in &item.exchange_materials {
                        ui.row().w_fill().items_center().gap(6).children(|ui| {
                            if let Some(next) = item_link_colored(ui, index, id, self.dark) {
                                action = Some(next);
                            }
                            ui.text(format!("×{qty}")).text_sm().mono();
                        });
                    }
                });
            }

            // ---- 6. Consumable Use Effects ----
            if !item.use_effects.is_empty() {
                section_card(ui, "使用效果", |ui| {
                    for eff in &item.use_effects {
                        match &eff.link {
                            None => {
                                ui.text(format!("• {}", eff.text)).text_sm().w_fill();
                            }
                            Some(UseEffectLink::Item(id)) => {
                                ui.row().w_fill().items_center().gap(6).children(|ui| {
                                    ui.text(format!("• {}：", eff.text)).text_sm().muted();
                                    if let Some(next) = item_link_colored(ui, index, *id, self.dark)
                                    {
                                        action = Some(next);
                                    }
                                    if let Some(cnt) = eff.count {
                                        ui.text(format!("×{cnt}")).text_sm().mono();
                                    }
                                });
                            }
                            Some(UseEffectLink::Monster(mid)) => {
                                let mname = self.resolve_monster_name(ui, session, index, *mid);
                                let count_text =
                                    eff.count.map_or(String::new(), |c| format!(" ×{c}"));
                                ui.row().w_fill().items_center().gap(6).children(|ui| {
                                    ui.text(format!(
                                        "• {mname} (#{mid}) · {}{count_text}",
                                        eff.text
                                    ))
                                    .text_sm();
                                    if let Some(mob_path) = index.monsters.get(mid)
                                        && ui
                                            .button("脚本")
                                            .small()
                                            .ghost()
                                            .tooltip(mob_path)
                                            .clicked()
                                    {
                                        action = Some(Action::Source(mob_path.clone()));
                                    }
                                });
                            }
                            Some(UseEffectLink::Apc(aid)) => {
                                let aname = index
                                    .apc_name(*aid)
                                    .map(str::to_owned)
                                    .unwrap_or_else(|| format!("APC #{aid}"));
                                let count_text =
                                    eff.count.map_or(String::new(), |c| format!(" ×{c}"));
                                ui.text(format!("• {aname} (#{aid}) · {}{count_text}", eff.text))
                                    .text_sm()
                                    .w_fill();
                            }
                        }
                    }
                });
            }

            // ---- 7. Avatar Selectable Options & Sockets ----
            if !item.avatar_options.is_empty() || !item.avatar_sockets.is_empty() {
                section_card(ui, "时装属性与徽章孔位", |ui| {
                    if !item.avatar_sockets.is_empty() {
                        ui.flow().w_fill().items_center().gap(6).children(|ui| {
                            ui.text("徽章孔位").text_sm().muted();
                            for sock in &item.avatar_sockets {
                                ui.badge(sock);
                            }
                        });
                    }
                    if !item.avatar_options.is_empty() {
                        ui.text(format!("可选属性（{} 项）", item.avatar_options.len()))
                            .text_sm()
                            .muted();
                        ui.flow().w_fill().gap(6).children(|ui| {
                            for opt in &item.avatar_options {
                                match opt {
                                    AvatarOption::Stat(text) => {
                                        ui.badge(text);
                                    }
                                    AvatarOption::SkillLevel {
                                        job,
                                        skill_id,
                                        delta,
                                    } => {
                                        let resolved = index.find_skill(job, *skill_id);
                                        let label = match resolved {
                                            Some((_, _, Some(sname))) => {
                                                format!("{sname} Lv {delta:+}")
                                            }
                                            _ => format!(
                                                "{}技能 #{skill_id} Lv {delta:+}",
                                                job_label(job)
                                            ),
                                        };
                                        if let Some((group_idx, entry, _)) = resolved {
                                            if ui
                                                .button(&label)
                                                .small()
                                                .outline()
                                                .tooltip(&entry.path)
                                                .clicked()
                                            {
                                                action = Some(Action::SkillInJob(
                                                    group_idx,
                                                    entry.path.clone(),
                                                ));
                                            }
                                        } else {
                                            ui.badge(label);
                                        }
                                    }
                                }
                            }
                        });
                    }
                });
            }

            // ---- 8. Skill Effects ([skill levelup] / [skill data up]) ----
            if !item.skill_effects.is_empty() {
                section_card(ui, "技能特效", |ui| {
                    // Render LevelUp entries first, then group DataUp entries by (job, skill_id).
                    let mut grouped_data_up: Vec<(&str, i32, Vec<&str>)> = Vec::new();
                    for eff in &item.skill_effects {
                        match eff {
                            SkillEffect::LevelUp {
                                job,
                                skill_id,
                                delta,
                            } => {
                                if let Some(next) =
                                    render_skill_level_row(ui, index, job, *skill_id, *delta)
                                {
                                    action = Some(next);
                                }
                            }
                            SkillEffect::DataUp {
                                job,
                                skill_id,
                                detail,
                            } => {
                                if let Some((_, _, details)) = grouped_data_up
                                    .iter_mut()
                                    .find(|(j, sid, _)| *j == job.as_str() && *sid == *skill_id)
                                {
                                    if !details.contains(&detail.as_str()) {
                                        details.push(detail.as_str());
                                    }
                                } else {
                                    grouped_data_up.push((
                                        job.as_str(),
                                        *skill_id,
                                        vec![detail.as_str()],
                                    ));
                                }
                            }
                        }
                    }
                    for (job, skill_id, details) in grouped_data_up {
                        let resolved = index.find_skill(job, skill_id);
                        let head = match resolved {
                            Some((_, _, Some(sname))) => {
                                format!("{} · {sname}", job_label(job))
                            }
                            _ => format!("{} · 技能 #{skill_id}", job_label(job)),
                        };
                        let joined = details.join("；");
                        ui.flow().w_fill().items_center().gap(6).children(|ui| {
                            if let Some((group_idx, entry, _)) = resolved {
                                if ui
                                    .button(&head)
                                    .small()
                                    .ghost()
                                    .tooltip(&entry.path)
                                    .clicked()
                                {
                                    action =
                                        Some(Action::SkillInJob(group_idx, entry.path.clone()));
                                }
                            } else {
                                ui.text(format!("• {head}")).text_sm();
                            }
                            ui.text(joined).text_sm().muted();
                        });
                    }
                });
            }

            // ---- 9. Conditional Effects ([if]/[then]) ----
            if !item.conditional_effects.is_empty() {
                section_card(ui, "触发效果", |ui| {
                    for line in &item.conditional_effects {
                        ui.text(format!("• {line}")).text_sm().w_fill();
                    }
                });
            }

            // ---- 10. Aura Effects ----
            if !item.aura_effects.is_empty() {
                section_card(ui, "光环效果", |ui| {
                    for line in &item.aura_effects {
                        ui.text(format!("• {line}")).text_sm().w_fill();
                    }
                });
            }

            // ---- 11. Explanations & Lore ----
            let mut explain_blocks: Vec<(&str, &str)> = Vec::new();
            for (title, opt) in [
                ("说明", item.explain.as_deref()),
                ("基础说明", item.basic_explain.as_deref()),
                ("详细说明", item.detail_explain.as_deref()),
                ("技能说明", item.skill_explain.as_deref()),
                ("辅助职业专属属性", item.buff_explain.as_deref()),
                ("背景故事", item.flavor_text.as_deref()),
            ] {
                if let Some(text) = opt
                    && !explain_blocks.iter().any(|(_, existing)| *existing == text)
                {
                    explain_blocks.push((title, text));
                }
            }
            if !explain_blocks.is_empty() {
                section_card(ui, "物品说明", |ui| {
                    for (title, text) in explain_blocks {
                        ui.text(title).text_sm().muted();
                        ui.text(text).text_sm().w_fill();
                    }
                });
            }

            // ---- 12. Recipe / Crafting ----
            if let Some(recipe) = &item.recipe {
                let mut heading = String::from("合成配方");
                if let Some(skill) = &recipe.craft_skill {
                    heading.push_str(&format!(" · {skill}"));
                }
                if let Some(rate) = recipe.creation_rate {
                    let pct = rate as f32 / 10.0;
                    heading.push_str(&format!(" · 成功率 {pct:.1}%"));
                }
                section_card(ui, &heading, |ui| {
                    if recipe.gold > 0 || !recipe.materials.is_empty() {
                        ui.text("所需材料").text_sm().muted();
                        if recipe.gold > 0 {
                            ui.text(format!("• 金币 ×{}", recipe.gold)).text_sm();
                        }
                        for &(mid, cnt) in &recipe.materials {
                            ui.row().w_fill().items_center().gap(8).children(|ui| {
                                if let Some(next) = item_link_colored(ui, index, mid, self.dark) {
                                    action = Some(next);
                                }
                                ui.text(format!("×{cnt}")).text_sm().mono();
                            });
                        }
                    }
                    if !recipe.bead_materials.is_empty() {
                        ui.text("制作宝珠额外材料").text_sm().muted();
                        for &(mid, cnt) in &recipe.bead_materials {
                            ui.row().w_fill().items_center().gap(8).children(|ui| {
                                if let Some(next) = item_link_colored(ui, index, mid, self.dark) {
                                    action = Some(next);
                                }
                                ui.text(format!("×{cnt}")).text_sm().mono();
                            });
                        }
                    }
                    if !recipe.products.is_empty() {
                        ui.text("合成产物").text_sm().muted();
                        for &(pid, cnt) in &recipe.products {
                            ui.row().w_fill().items_center().gap(8).children(|ui| {
                                if let Some(next) = item_link_colored(ui, index, pid, self.dark) {
                                    action = Some(next);
                                }
                                ui.text(format!("×{cnt}")).text_sm().mono();
                            });
                        }
                    }
                });
            }

            // ---- 13. Emancipate (异界解封 / 转换) ----
            if let Some(em) = &item.emancipate {
                section_card(ui, "能力解封 / 转换", |ui| {
                    if let Some(exp) = &em.explain {
                        ui.text(exp).text_sm().w_fill();
                    }
                    if !em.inputs.is_empty() {
                        ui.text("消耗材料").text_sm().muted();
                        for &(id, cnt) in &em.inputs {
                            ui.row().w_fill().items_center().gap(8).children(|ui| {
                                if let Some(next) = item_link_colored(ui, index, id, self.dark) {
                                    action = Some(next);
                                }
                                ui.text(format!("×{cnt}")).text_sm().mono();
                            });
                        }
                    }
                    if !em.outputs.is_empty() {
                        ui.text("解封产物").text_sm().muted();
                        for &(id, cnt) in &em.outputs {
                            ui.row().w_fill().items_center().gap(8).children(|ui| {
                                if let Some(next) = item_link_colored(ui, index, id, self.dark) {
                                    action = Some(next);
                                }
                                ui.text(format!("×{cnt}")).text_sm().mono();
                            });
                        }
                    }
                });
            }

            // ---- 14. Equipment Set / Part Set / Avatar Try-on ----
            if item.set.is_some() || item.part_set_index.is_some() || item.is_avatar {
                section_card(ui, "套装与外观预览", |ui| {
                    if let Some(next_path) = self.visual.item(ui, session, index, &path, item) {
                        action = Some(Action::Item(next_path));
                    }
                });
            }

            // ---- 15. Package / Selection Box Contents ----
            if let Some(pkg) = &item.package {
                let title = match pkg.selection_num {
                    Some(n) => format!("{}（任选 {n} 项）", pkg.kind_label),
                    None => pkg.kind_label.clone(),
                };
                let expanded = self.expanded_package;
                let mut toggle_expand = false;
                let has_overflow = pkg.guaranteed.len() > 48
                    || pkg.selections.len() > 48
                    || pkg.categories.iter().any(|c| c.items.len() > 32);
                section_card(ui, &title, |ui| {
                    if let Some(icon) = &pkg.preview_image
                        && let Some(bmp) = self.bitmap(session, icon)
                    {
                        preview_bitmap(ui, &bmp, 160.0, "礼包预览图");
                    }
                    if !pkg.guaranteed.is_empty() {
                        ui.text(format!("固定包含（{} 项）", pkg.guaranteed.len()))
                            .text_sm()
                            .muted();
                        let limit = if expanded { pkg.guaranteed.len() } else { 48 };
                        for &(id, cnt) in pkg.guaranteed.iter().take(limit) {
                            ui.row().w_fill().items_center().gap(8).children(|ui| {
                                if let Some(next) = item_link_colored(ui, index, id, self.dark) {
                                    action = Some(next);
                                }
                                ui.text(format!("×{cnt}")).text_sm().mono();
                            });
                        }
                    }
                    if !pkg.selections.is_empty() {
                        ui.text(format!("可选包含（{} 项）", pkg.selections.len()))
                            .text_sm()
                            .muted();
                        let limit = if expanded { pkg.selections.len() } else { 48 };
                        for &(id, cnt) in pkg.selections.iter().take(limit) {
                            ui.row().w_fill().items_center().gap(8).children(|ui| {
                                if let Some(next) = item_link_colored(ui, index, id, self.dark) {
                                    action = Some(next);
                                }
                                ui.text(format!("×{cnt}")).text_sm().mono();
                            });
                        }
                    }
                    for cat in &pkg.categories {
                        ui.text(format!("{}（{} 项）", cat.label, cat.items.len()))
                            .text_sm()
                            .font_semibold();
                        let limit = if expanded { cat.items.len() } else { 32 };
                        for &(id, cnt) in cat.items.iter().take(limit) {
                            let rec = cat.recommend.contains(&id);
                            ui.row().w_fill().items_center().gap(8).children(|ui| {
                                if rec {
                                    ui.badge("推荐");
                                }
                                if let Some(next) = item_link_colored(ui, index, id, self.dark) {
                                    action = Some(next);
                                }
                                ui.text(format!("×{cnt}")).text_sm().mono();
                            });
                        }
                    }
                    if has_overflow {
                        let total = pkg.guaranteed.len()
                            + pkg.selections.len()
                            + pkg.categories.iter().map(|c| c.items.len()).sum::<usize>();
                        let label = if expanded {
                            "收起列表".to_owned()
                        } else {
                            format!("展开全部（共 {total} 项）")
                        };
                        if ui.button(&label).small().ghost().clicked() {
                            toggle_expand = true;
                        }
                    }
                });
                if toggle_expand {
                    self.expanded_package = !self.expanded_package;
                }
            }

            // ---- 16. Prize Pool / Jar / Booster ----
            if let Some(pool) = &item.prize_pool {
                let total: i64 = pool
                    .prizes
                    .iter()
                    .map(|(_, weight, _)| i64::from(*weight))
                    .sum();
                let base = match (pool.rate_base, pool.fallback.is_some()) {
                    (Some(n), true) => i64::from(n).max(total),
                    (Some(n), false) => i64::from(n),
                    (None, _) => total,
                };
                // Sort copy by weight descending for clean readability
                let mut sorted = pool.prizes.clone();
                sorted.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));

                // Rarity distribution summary if catalog metadata is ready
                let mut dist: BTreeMap<i32, usize> = BTreeMap::new();
                for &(id, _, _) in &sorted {
                    if let Some(idx) = index.item_index(id)
                        && let Some(r) = index.item_summary(idx).rarity
                    {
                        *dist.entry(r).or_default() += 1;
                    }
                }
                let dist_text: String = dist
                    .iter()
                    .rev()
                    .map(|(&r, &n)| format!("{} {n}", rarity_short(r)))
                    .collect::<Vec<_>>()
                    .join(" · ");

                section_card(ui, "袖珍罐奖池", |ui| {
                    let mut meta_parts = vec![format!("{} 项", sorted.len())];
                    if !dist_text.is_empty() {
                        meta_parts.push(dist_text);
                    }
                    meta_parts.push("按概率降序".into());
                    ui.text(meta_parts.join(" · ")).text_sm().muted();
                    if let Some((id, count)) = pool.fallback {
                        ui.row().items_center().w_fill().gap(10).children(|ui| {
                            ui.badge("兜底");
                            if let Some(next) = item_link_colored(ui, index, id, self.dark) {
                                action = Some(next);
                            }
                            ui.text(format!(
                                "×{count} · {}",
                                prize_chance_text(base - total, base)
                            ))
                            .muted()
                            .text_sm()
                            .mono();
                        });
                    }
                    let list_h = (sorted.len().min(10) * 30) as f32;
                    let dark = self.dark;
                    ui.key(("prize_pool", &path), |ui| {
                        ui.list(sorted.len())
                            .row_height(30)
                            .h(list_h)
                            .scrollbar(Scrollbar::Auto)
                            .show(|ui, i| {
                                let (id, weight, count) = sorted[i];
                                ui.row()
                                    .items_center()
                                    .w_fill()
                                    .pr(12)
                                    .gap(10)
                                    .children(|ui| {
                                        if let Some(next) = item_link_colored(ui, index, id, dark) {
                                            action = Some(next);
                                        }
                                        ui.spacer();
                                        ui.text(format!(
                                            "×{count} · {}",
                                            prize_chance_text(i64::from(weight), base)
                                        ))
                                        .text_sm()
                                        .mono()
                                        .tooltip(format!("权重 {weight}"));
                                    });
                            });
                    });
                });
            }

            // ---- 17. Field Image & Reverse Usage Lookup ----
            if item.field_image.is_some() {
                ui.row().w_fill().items_center().gap(8).children(|ui| {
                    if ui
                        .button(if self.field_preview {
                            "收起地面图像"
                        } else {
                            "查看地面图像"
                        })
                        .small()
                        .outline()
                        .clicked()
                    {
                        self.field_preview = !self.field_preview;
                    }
                });
                if self.field_preview
                    && let Some(icon) = &item.field_image
                {
                    if let Some(bitmap) = self.bitmap(session, icon) {
                        preview_bitmap(ui, &bitmap, 90.0, "地面图像");
                    } else {
                        ui.text("地面图像暂不可用")
                            .muted()
                            .text_sm()
                            .tooltip(&icon.path);
                    }
                }
            }

            ui.separator();
            if let Some(usage_action) = self.usages.show(ui, session, index, &path) {
                action = Some(usage_action);
            }
        });

        action
    }

    fn resolve_monster_name(
        &mut self,
        ui: &mut Ui<'_>,
        session: &WorkspaceSession,
        index: &GameIndex,
        id: i32,
    ) -> String {
        if let Some(cached) = self.monster_names.get(&id) {
            return cached.clone();
        }
        let fallback = format!("怪物 #{id}");
        let Some(path) = index.monsters.get(&id) else {
            return self.cache_monster_name(id, fallback);
        };
        let Some(source) = session.source.as_ref() else {
            return fallback;
        };
        let Ok(guard) = source.try_read() else {
            ui.request_repaint_after(std::time::Duration::from_millis(50));
            return fallback;
        };
        let resolved = guard.script_name(path).unwrap_or(fallback);
        self.cache_monster_name(id, resolved)
    }

    fn cache_monster_name(&mut self, id: i32, name: String) -> String {
        if self.monster_names.len() >= 512 {
            self.monster_names.clear();
        }
        self.monster_names.insert(id, name.clone());
        name
    }
}

fn section_card(ui: &mut Ui<'_>, title: &str, body: impl FnOnce(&mut Ui<'_>)) {
    ui.column()
        .w_fill()
        .p(12)
        .gap(8)
        .rounded_md()
        .bg_surface()
        .children(|ui| {
            ui.text(title).font_semibold();
            body(ui);
        });
}

enum LinkedLoad {
    Busy,
    Ready(Option<Box<Item>>),
}

fn load_linked_item(session: &WorkspaceSession, index: &GameIndex, id: i32) -> LinkedLoad {
    let Some(entry) = index.item(id) else {
        return LinkedLoad::Ready(None);
    };
    let Some(source) = session.source.as_ref() else {
        return LinkedLoad::Ready(None);
    };
    let Ok(guard) = source.try_read() else {
        return LinkedLoad::Busy;
    };
    LinkedLoad::Ready(Item::read(&guard, &entry.path).map(Box::new))
}

fn render_skill_level_row(
    ui: &mut Ui<'_>,
    index: &GameIndex,
    job: &str,
    skill_id: i32,
    delta: i32,
) -> Option<Action> {
    let resolved = index.find_skill(job, skill_id);
    let label = match resolved {
        Some((_, _, Some(sname))) => {
            format!("{} · {sname} Lv {delta:+}", job_label(job))
        }
        _ => format!("{} · 技能 #{skill_id} Lv {delta:+}", job_label(job)),
    };
    if let Some((group_idx, entry, _)) = resolved {
        let mut clicked_action = None;
        ui.row().w_fill().items_center().gap(6).children(|ui| {
            if ui
                .button(&label)
                .small()
                .ghost()
                .tooltip(&entry.path)
                .clicked()
            {
                clicked_action = Some(Action::SkillInJob(group_idx, entry.path.clone()));
            }
        });
        clicked_action
    } else {
        ui.text(format!("• {label}")).text_sm().w_fill();
        None
    }
}

fn render_enchant_entries(
    ui: &mut Ui<'_>,
    index: &GameIndex,
    entries: &[EnchantEntry],
) -> Option<Action> {
    let mut action = None;
    let tile_bg = ui.theme().background;
    for entry in entries {
        match entry {
            EnchantEntry::Stat(line) => {
                ui.column()
                    .w_fill()
                    .p(6)
                    .rounded_sm()
                    .bg(tile_bg)
                    .children(|ui| {
                        ui.text(line).text_sm().w_fill();
                    });
            }
            EnchantEntry::SkillLevel {
                job,
                skill_id,
                delta,
            } => {
                if let Some(next) = render_skill_level_row(ui, index, job, *skill_id, *delta) {
                    action = Some(next);
                }
            }
            EnchantEntry::SkillDataUp {
                job,
                skill_id,
                detail,
            } => {
                let resolved = index.find_skill(job, *skill_id);
                let head = match resolved {
                    Some((_, _, Some(sname))) => format!("{} · {sname}", job_label(job)),
                    _ => format!("{} · 技能 #{skill_id}", job_label(job)),
                };
                ui.flow().w_fill().items_center().gap(6).children(|ui| {
                    if let Some((group_idx, entry, _)) = resolved {
                        if ui
                            .button(&head)
                            .small()
                            .ghost()
                            .tooltip(&entry.path)
                            .clicked()
                        {
                            action = Some(Action::SkillInJob(group_idx, entry.path.clone()));
                        }
                    } else {
                        ui.text(format!("• {head}")).text_sm();
                    }
                    ui.text(detail).text_sm().muted();
                });
            }
            EnchantEntry::UpgradeGroup {
                level,
                entries: sub,
                pvp_diff,
            } => {
                let tag = if *level == 0 {
                    "初始".to_owned()
                } else {
                    format!("升级 +{level}")
                };
                ui.row()
                    .w_fill()
                    .items_center()
                    .p(6)
                    .gap(8)
                    .rounded_sm()
                    .bg(tile_bg)
                    .children(|ui| {
                        ui.badge(&tag);
                        ui.column().w_fill().min_w(0).gap(4).children(|ui| {
                            for child in sub {
                                match child {
                                    EnchantEntry::Stat(s) => {
                                        ui.text(s).text_sm().w_fill();
                                    }
                                    EnchantEntry::SkillLevel {
                                        job,
                                        skill_id,
                                        delta,
                                    } => {
                                        if let Some(next) = render_skill_level_row(
                                            ui, index, job, *skill_id, *delta,
                                        ) {
                                            action = Some(next);
                                        }
                                    }
                                    EnchantEntry::SkillDataUp {
                                        job,
                                        skill_id,
                                        detail,
                                    } => {
                                        let name = index
                                            .find_skill(job, *skill_id)
                                            .and_then(|(_, _, n)| n)
                                            .map(|n| format!("{} · {n} {detail}", job_label(job)))
                                            .unwrap_or_else(|| child.plain_text());
                                        ui.text(name).text_sm().w_fill();
                                    }
                                    EnchantEntry::UpgradeGroup { .. } => {
                                        ui.text(child.plain_text()).text_sm().w_fill();
                                    }
                                }
                            }
                            if !pvp_diff.is_empty() {
                                ui.text(format!("决斗场：{}", pvp_diff.join("，")))
                                    .text_sm()
                                    .muted()
                                    .w_fill();
                            }
                        });
                    });
            }
        }
    }
    action
}

fn item_link_colored(ui: &mut Ui<'_>, index: &GameIndex, id: i32, dark: bool) -> Option<Action> {
    let label = item_label(index, id);
    if let Some(idx) = index.item_index(id) {
        let entry = &index.items[idx];
        let color: Option<Color> = index
            .item_summary(idx)
            .rarity
            .and_then(|r| item_rarity_color(r, dark));
        let mut theme = ui.theme();
        if let Some(c) = color {
            theme.foreground = c;
        }
        let clicked = ui.with_theme(theme, |ui| {
            ui.button(&label)
                .small()
                .ghost()
                .tooltip(&entry.path)
                .clicked()
        });
        if clicked {
            return Some(Action::Item(entry.path.clone()));
        }
    } else {
        ui.text(label).text_sm().muted();
    }
    None
}

fn prize_chance_text(weight: i64, base: i64) -> String {
    if weight <= 0 || base <= 0 {
        return "0%".into();
    }
    if weight >= base {
        return "100%".into();
    }
    let pct = (weight as f64) * 100.0 / (base as f64);
    if pct < 0.0001 {
        return "<0.0001%".into();
    }
    let raw = if pct < 0.01 {
        format!("{pct:.4}")
    } else if pct < 1.0 {
        format!("{pct:.3}")
    } else {
        format!("{pct:.2}")
    };
    let trimmed = raw.trim_end_matches('0').trim_end_matches('.');
    if trimmed == "100" {
        return "99.99%".into();
    }
    format!("{trimmed}%")
}

fn format_weight(weight: i32) -> String {
    if weight >= 1000 {
        format!("{:.2} kg", weight as f64 / 1000.0)
    } else {
        format!("{weight} g")
    }
}

fn format_millis(ms: i32) -> String {
    if ms >= 60_000 && ms % 60_000 == 0 {
        format!("{} 分钟", ms / 60_000)
    } else if ms >= 1000 && ms % 1000 == 0 {
        format!("{} 秒", ms / 1000)
    } else if ms >= 1000 {
        format!("{:.1} 秒", ms as f64 / 1000.0)
    } else {
        format!("{ms} 毫秒")
    }
}

// SPDX-License-Identifier: GPL-3.0-only
use super::*;
use crate::core::game_data::{SkillGroup, SkillLearning, SkillLimits};
use cpui::{Font, Painter};

impl GameDataUi {
    pub(super) fn skill_context(&self) -> SkillContext {
        SkillContext {
            growtype: if self.current_view() == View::Tree {
                self.tree_skill_slot
            } else {
                Some(self.location.skill_slot)
            },
            awakening: self.location.awakening,
        }
    }

    pub(super) fn skill_stage(&mut self, ui: &mut Ui<'_>, group: &SkillGroup, slot: Option<usize>) {
        let job = slot.and_then(|slot| group.growtype(slot));
        let old = self.location.awakening;
        if job.is_none_or(|job| !job.supports(old)) {
            self.location.awakening = Awakening::None;
        }
        if let Some(job) = job.filter(|job| job.stages[0]) {
            let options: Vec<_> = Awakening::ALL
                .into_iter()
                .filter(|&stage| job.supports(stage))
                .map(|stage| {
                    let label = match stage {
                        Awakening::None => "未觉醒",
                        Awakening::First => "一觉",
                        Awakening::Second => "二觉",
                        Awakening::Third => "三觉",
                    };
                    (
                        stage,
                        job.awakening_name(stage)
                            .map_or_else(|| label.to_owned(), |name| format!("{label} · {name}")),
                    )
                })
                .collect();
            ui.row().items_center().gap(8).children(|ui| {
                ui.text("觉醒阶段").text_sm();
                ui.select(&mut self.location.awakening, &options)
                    .w(212)
                    .aria_label("觉醒阶段");
            });
        } else if slot.is_none() {
            ui.text("当前分支未能关联到角色脚本的转职编号。")
                .muted()
                .text_sm();
        }
        if old != self.location.awakening {
            self.skill_level = None;
        }
    }

    pub(super) fn skill_status(
        &self,
        ui: &mut Ui<'_>,
        index: &GameIndex,
        granted: Option<i32>,
        learning: &SkillLearning,
        limits: SkillLimits,
        rank: Option<i32>,
    ) {
        let context = self.skill_context();
        match limits.cap {
            Some(0) => {
                let job = index
                    .skills
                    .get(self.location.job)
                    .and_then(|group| group.growtype(context.growtype?));
                let future = Awakening::ALL.into_iter().find(|&stage| {
                    stage.stage() > context.awakening.stage()
                        && job.is_some_and(|job| job.supports(stage))
                        && learning
                            .limits(SkillContext {
                                awakening: stage,
                                ..context
                            })
                            .cap
                            .is_some_and(|cap| cap > 0)
                });
                ui.text(match (granted, future) {
                    (Some(_), _) => "当前阶段没有可加点的等级",
                    (_, Some(Awakening::First)) => "一觉后开放加点",
                    (_, Some(Awakening::Second)) => "二觉后开放加点",
                    (_, Some(Awakening::Third)) => "三觉后开放加点",
                    _ => "当前转职与觉醒阶段无法加点",
                })
                .text_sm();
            }
            Some(cap) => {
                ui.text(format!("当前阶段学习上限 · 技能 Lv.{cap}"))
                    .text_sm();
            }
            None => {
                ui.text("当前阶段的学习上限未知").text_sm().muted();
            }
        }
        if let Some(first) = limits.level_for_rank(1) {
            ui.text(format!("初学门槛 · 角色 Lv.{first}")).text_sm();
        }
        if let Some(rank) = granted {
            ui.text(format!("觉醒时授予 · 技能 Lv.{rank}")).text_sm();
        }
        if let Some(level) = self.preview_level() {
            if let Some(rank) = rank.filter(|&rank| rank > 0) {
                ui.text(
                    if limits.has_known_rank_interval() || limits.cap == Some(rank) {
                        format!("角色 Lv.{level} · 等级条件允许升至技能 Lv.{rank}")
                    } else {
                        format!("角色 Lv.{level} · 已确认技能 Lv.{rank}，后续门槛未知")
                    },
                )
                .text_sm();
            }
            if let Some((next, threshold)) = limits.next_rank_after(level, granted.unwrap_or(0)) {
                ui.text(format!("下一级 · 角色 Lv.{threshold} → 技能 Lv.{next}"))
                    .text_sm();
                if let Some((sp, tp)) = learning.learning_cost(next) {
                    let points = match (sp, tp) {
                        (_, 0) => format!("{sp} SP"),
                        (0, _) => format!("{tp} TP"),
                        _ => format!("{sp} SP / {tp} TP"),
                    };
                    ui.text(format!("下一级基础消耗 · {points}")).text_sm();
                }
            }
        } else if let Some(next) = limits.level_for_rank(2) {
            ui.text(format!("升至技能 Lv.2 · 角色 Lv.{next}")).text_sm();
        }
    }

    pub(super) fn preview_level(&self) -> Option<i32> {
        self.level_query
            .trim()
            .parse::<i32>()
            .ok()
            .filter(|n| *n > 0)
    }

    pub(super) fn learning_at_level<'a>(
        &mut self,
        ui: &mut Ui<'_>,
        index: &GameIndex,
        entries: impl IntoIterator<Item = &'a Entry>,
        mut open: impl FnMut(&Entry) -> Option<Action>,
    ) -> Option<Action> {
        ui.row().items_center().gap(8).children(|ui| {
            ui.text("按角色等级查解锁").text_sm();
            ui.text_input(&mut self.level_query)
                .w(82)
                .placeholder("如 20")
                .aria_label("查询角色等级");
            if !self.level_query.is_empty() && ui.button("清除").small().ghost().clicked() {
                self.level_query.clear();
            }
        });
        let level = self.preview_level()?;
        let context = self.skill_context();
        let mut results: Vec<_> = entries
            .into_iter()
            .filter_map(|entry| {
                let skill = index.skill_info.get(&entry.path)?;
                Some((
                    skill.learning.limits(context).rank_starting_at(level)?,
                    skill.name.as_str(),
                    entry,
                ))
            })
            .collect();
        results.sort_by_key(|&(rank, name, _)| (rank != 1, name));
        if results.is_empty() {
            ui.text(format!("角色 Lv.{level} 没有新的脚本等级门槛"))
                .muted()
                .text_sm();
            return None;
        }
        let mut action = None;
        ui.text(format!(
            "角色 Lv.{level} · {} 项达到等级门槛",
            results.len()
        ))
        .text_sm()
        .muted();
        let columns = match ui.window_size().0 {
            w if w >= 1100.0 => 3,
            w if w >= 780.0 => 2,
            _ => 1,
        };
        let rows = results.len().div_ceil(columns);
        let viewport_height = rows.min(3) as f32 * ui.theme().row_height;
        ui.column().w_fill().h(viewport_height).children(|ui| {
            ui.list(rows)
                .fill()
                .scrollbar(Scrollbar::Auto)
                .show(|ui, row| {
                    ui.grid_cols(columns as u32).w_fill().gap(4).children(|ui| {
                        let start = row * columns;
                        let end = (start + columns).min(results.len());
                        for &(rank, name, entry) in &results[start..end] {
                            let label = if rank == 1 {
                                format!("初学 {name}")
                            } else {
                                format!("{name} → 技能 Lv.{rank}")
                            };
                            if list_button(ui, &label, &label, None, false) {
                                action = open(entry);
                            }
                        }
                    });
                });
        });
        action
    }

    pub(super) fn learning_details(
        ui: &mut Ui<'_>,
        index: &GameIndex,
        group: &SkillGroup,
        path: &str,
        learning: &SkillLearning,
        context: SkillContext,
    ) -> Option<Action> {
        let mut action = None;
        if !learning.prerequisite.is_empty() {
            ui.text("需要的前置技能").muted().text_sm();
            for &(id, rank) in &learning.prerequisite {
                if let Some(entry) = group.skills.iter().find(|entry| entry.id == Some(id)) {
                    let limit = index
                        .skill_info
                        .get(&entry.path)
                        .and_then(|skill| skill.learning.limits(context).cap);
                    let limit = limit
                        .into_iter()
                        .chain(group.granted_rank(context, id))
                        .max();
                    let note = if limit.is_some_and(|cap| cap < rank) {
                        " · 当前阶段未达所需上限"
                    } else {
                        ""
                    };
                    if relation_button(ui, index, entry, format_args!("技能 Lv.{rank}{note}")) {
                        action = Some(Action::Skill(entry.path.clone()));
                    }
                } else {
                    ui.text(format!("技能 #{id} · 技能 Lv.{rank}")).text_sm();
                }
            }
        }
        let current_id = group
            .skills
            .iter()
            .find(|entry| entry.path == path)
            .and_then(|entry| entry.id)?;
        let related: Vec<_> = group
            .skills
            .iter()
            .filter_map(|entry| {
                let other = index.skill_info.get(&entry.path)?;
                let limits = other.learning.limits(context);
                if limits.cap == Some(0) {
                    return None;
                }
                let required = other
                    .learning
                    .prerequisite
                    .iter()
                    .find(|(id, _)| *id == current_id)?;
                Some((required.1, limits.level_for_rank(1), entry))
            })
            .collect();
        if !related.is_empty() {
            ui.text("达到指定技能等级后可作为前置").text_sm().muted();
            for (rank, level, entry) in related {
                let detail = level.map_or_else(
                    || format!("本技能 Lv.{rank}"),
                    |level| format!("本技能 Lv.{rank} · 角色 Lv.{level}"),
                );
                if relation_button(ui, index, entry, detail) {
                    action = Some(Action::Skill(entry.path.clone()));
                }
            }
        }
        action
    }
}

fn relation_button(
    ui: &mut Ui<'_>,
    index: &GameIndex,
    entry: &Entry,
    detail: impl std::fmt::Display,
) -> bool {
    let name = index
        .skill_info
        .get(&entry.path)
        .map_or_else(|| short(&entry.path), |skill| skill.name.as_str());
    ui.button(format!("{name} · {detail}"))
        .small()
        .ghost()
        .clicked()
}

pub(super) fn paint_arrow(
    p: &mut Painter<'_>,
    from: (f32, f32),
    to: (f32, f32),
    rank: i32,
    active: bool,
) {
    let (dx, dy) = (to.0 - from.0, to.1 - from.1);
    let horizontal = dy.abs() < 36.0;
    let (start, end, first_bend, last_bend) = if horizontal {
        let start = (from.0 + dx.signum() * 17.0, from.1);
        let end = (to.0 - dx.signum() * 19.0, to.1);
        let middle = (start.0 + end.0) / 2.0;
        (start, end, (middle, start.1), (middle, end.1))
    } else {
        // Leave titles below each icon clear when the edge exits downwards.
        let start = if dy > 0.0 {
            (from.0, from.1 + 54.0)
        } else {
            (from.0, from.1 - 17.0)
        };
        let end = if dy > 0.0 {
            (to.0, to.1 - 19.0)
        } else {
            (to.0, to.1 + 55.0)
        };
        let middle = (start.1 + end.1) / 2.0;
        (start, end, (start.0, middle), (end.0, middle))
    };
    let color = if active {
        p.theme().accent
    } else {
        p.theme().muted_foreground
    };
    let width = if active { 2.2 } else { 1.2 };
    for [a, b] in [
        [start, first_bend],
        [first_bend, last_bend],
        [last_bend, end],
    ] {
        if a != b {
            p.line(a, b, width, color);
        }
    }
    let direction = if horizontal {
        (dx.signum(), 0.0)
    } else {
        (0.0, dy.signum())
    };
    for side in [-1.0, 1.0] {
        let wing = (
            end.0 - direction.0 * 6.0 - direction.1 * 4.0 * side,
            end.1 - direction.1 * 6.0 + direction.0 * 4.0 * side,
        );
        p.line(wing, end, width, color);
    }
    if active {
        p.text(
            Font::ui(11.0),
            (first_bend.0 + 4.0, first_bend.1 - 12.0),
            format!("Lv.{rank}"),
            color,
        );
    }
}

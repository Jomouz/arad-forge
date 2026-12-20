// SPDX-License-Identifier: GPL-3.0-only
use super::*;
use crate::core::game_data::{SkillNode, SkillTree};
use cpui::{CursorIcon, Painter};

type Point = (f32, f32);
type Position = (i32, i32);

// Express both script formats in the same display grid. Only pointer deltas are
// converted back: centering, padding and collision offsets never enter the PVF.
const CELL: i64 = 47;
const PITCH: Point = (132.0, 116.0);
const TILE: Point = (100.0, 84.0);

struct Layout {
    centers: Vec<Point>,
    size: Point,
}

impl Layout {
    fn new(nodes: &[SkillNode]) -> Self {
        let mut raw: Vec<_> = nodes
            .iter()
            .enumerate()
            .map(|(i, n)| {
                let unit = if n.pixels { 1 } else { CELL };
                (i64::from(n.y) * unit, i64::from(n.x) * unit, i)
            })
            .collect();
        raw.sort_unstable();
        let left = raw.iter().map(|&(_, x, _)| x).min().unwrap_or(0);
        let top = raw.first().map_or(0, |p| p.0);
        let mut centers = vec![(0.0, 0.0); nodes.len()];
        let mut occupied = BTreeMap::new();
        let mut extent = (0.0_f32, 0.0_f32);
        for (y, x, i) in raw {
            // Stacked and near-coincident icons must all remain selectable.
            let y = occupied
                .range(x - 36..=x + 36)
                .map(|(_, &last)| last + 36)
                .fold(y, i64::max);
            occupied.insert(x, y);
            let u = (x - left) as f32 / CELL as f32 * PITCH.0;
            let v = (y - top) as f32 / CELL as f32 * PITCH.1;
            centers[i] = (u, v);
            extent = (extent.0.max(u), extent.1.max(v));
        }
        for p in &mut centers {
            p.0 -= extent.0 * 0.5;
            p.1 -= extent.1 * 0.5;
        }
        Self {
            centers,
            size: (extent.0 + TILE.0, extent.1 + TILE.1),
        }
    }

    fn fit(&self, viewport: Point) -> f32 {
        ((viewport.0 - 16.0).max(1.0) / self.size.0).min((viewport.1 - 16.0).max(1.0) / self.size.1)
    }
}

#[derive(Clone, Copy)]
enum Drag {
    Pan {
        start: Point,
        pan: Point,
    },
    Node {
        start: Point,
        index: usize,
        origin: Position,
    },
}

fn shifted(node: &SkillNode, origin: Position, delta: Point, scale: f32) -> Position {
    let (units, max) = if node.pixels {
        (CELL as f32, 10000)
    } else {
        (1.0, 255)
    };
    let axis = |value: i32, distance: f32, pitch: f32| {
        let diff = (distance * units / (pitch * scale)).round() as i32;
        if diff == 0 {
            value
        } else {
            value.saturating_add(diff).clamp(0, max)
        }
    };
    (
        axis(origin.0, delta.0, PITCH.0),
        axis(origin.1, delta.1, PITCH.1),
    )
}

#[derive(Default)]
pub(super) struct SkillCanvas {
    path: String,
    branch: usize,
    branch_name: String,
    zoom: Option<f32>,
    pan: Point,
    drag: Option<Drag>,
    locate: bool,
    details: bool,
}

impl SkillCanvas {
    pub(super) fn cancel_drag(&mut self) {
        self.drag = None;
    }

    fn position_key(&self, selected: usize, id: i32) -> String {
        format!(
            "{}/tree/{}/{}/{selected}/{id}",
            self.path, self.branch, self.branch_name
        )
    }

    fn toolbar(&mut self, ui: &mut Ui<'_>, fit: f32) -> f32 {
        let zoom = self.zoom.unwrap_or(fit);
        ui.row().w_fill().items_center().gap(4).children(|ui| {
            let minus = ui.button("缩小").small().outline().clicked();
            let reset = ui
                .button(format!("{:.0}%", zoom * 100.0))
                .small()
                .ghost()
                .tooltip("恢复 100% 并定位所选技能")
                .clicked();
            let plus = ui.button("放大").small().outline().clicked();
            if minus || plus || reset {
                let next = if reset {
                    1.0
                } else if plus {
                    (zoom * 1.25).min(3.0)
                } else {
                    (zoom / 1.25).max(fit.min(0.2))
                };
                self.pan = (self.pan.0 * next / zoom, self.pan.1 * next / zoom);
                self.zoom = Some(next);
                self.locate |= reset;
            }
            if ui.button("适应窗口").small().outline().clicked() {
                self.zoom = None;
                self.pan = (0.0, 0.0);
                self.locate = false;
            }
            if ui
                .button("定位所选")
                .icon(IconName::Locate)
                .icon_only()
                .small()
                .ghost()
                .tooltip("定位所选技能 · 拖动空白处平移")
                .clicked()
            {
                self.locate = true;
            }
        });
        self.zoom.unwrap_or(fit)
    }
}

impl GameDataUi {
    pub(super) fn tree_detail(
        &mut self,
        ui: &mut Ui<'_>,
        session: &mut WorkspaceSession,
        source: &Arc<RwLock<Source>>,
        index: &GameIndex,
        tree: &SkillTree,
        writable: bool,
    ) -> Option<Action> {
        self.location.sub = self.location.sub.min(tree.variants.len().saturating_sub(1));
        let Some(branch) = tree
            .variants
            .get(self.location.sub)
            .filter(|b| !b.nodes.is_empty())
        else {
            ui.text("此分支没有可读取的技能位置").muted();
            return None;
        };
        if self.canvas.path != self.location.path
            || self.canvas.branch != self.location.sub
            || self.canvas.branch_name != branch.name
        {
            self.canvas = SkillCanvas {
                path: self.location.path.clone(),
                branch: self.location.sub,
                branch_name: branch.name.clone(),
                ..Default::default()
            };
        }
        let nodes = &branch.nodes;
        self.location.selected = self.location.selected.min(nodes.len() - 1);
        let Some(group) = index.skills.get(self.location.job) else {
            ui.text("当前 PVF 未找到对应职业").muted();
            return None;
        };
        let skills: HashMap<_, _> = group
            .skills
            .iter()
            .filter_map(|entry| Some((entry.id?, entry)))
            .collect();
        let scale = ui.theme().text_scale.max(1.0);
        let wide = ui.available_width().min(ui.window_size().0) >= 706.0 * scale;
        self.tree_skill_slot = group.branch_slot(branch);
        ui.row().w_fill().items_center().gap(8).children(|ui| {
            ui.heading(branch_name(&branch.name))
                .w_fill()
                .truncate()
                .tooltip(&branch.name);
            self.skill_stage(ui, group, self.tree_skill_slot);
        });
        let mut selected = None;
        self.learning_at_level(
            ui,
            index,
            nodes
                .iter()
                .filter_map(|node| skills.get(&node.id).copied()),
            |entry| {
                selected = nodes.iter().position(|node| Some(node.id) == entry.id);
                None
            },
        );
        if let Some(selected) = selected {
            self.select_tree_node(selected);
            self.canvas.locate = true;
        }

        // Keep the selected name and both inspector actions above the canvas on
        // a small screen, rather than after the last row of a very tall tree.
        if !wide {
            let id = nodes[self.location.selected].id;
            let name = skills
                .get(&id)
                .and_then(|e| index.skill_info.get(&e.path))
                .map_or("技能", |s| &s.name);
            ui.row().w_fill().items_center().gap(6).children(|ui| {
                ui.text(format!("{name} · #{id}"))
                    .w_fill()
                    .truncate()
                    .tooltip(name);
                if self.canvas.details || self.position {
                    if ui.button("返回画布").small().outline().clicked() {
                        self.canvas.details = false;
                        self.position = false;
                    }
                } else {
                    if ui.button("技能详情").small().outline().clicked() {
                        self.canvas.details = true;
                    }
                    if ui.button("调整位置").small().ghost().clicked() {
                        self.position = true;
                    }
                }
            });
        }
        let style = if wide {
            Style::row().items_start()
        } else {
            Style::column()
        };
        let action = ui.container(style.w_fill().gap(10)).children(|ui| {
            let draw = |state: &mut Self, ui: &mut Ui<'_>, session: &mut WorkspaceSession| {
                ui.column().w_fill().min_w(0).gap(6).children(|ui| {
                    ui.key((state.location.path.clone(), state.location.sub), |ui| {
                        state.tree_nodes(ui, session, index, nodes, &skills, writable)
                    });
                });
            };
            if wide || (!self.canvas.details && !self.position) {
                draw(self, ui, session);
                if !wide {
                    return None;
                }
            }
            let node = &nodes[self.location.selected];
            let pane = ui.column().gap(8).p(10).rounded_md().bg_surface();
            let pane = if wide {
                pane.w(332.0 * scale)
            } else {
                pane.w_fill()
            };
            let action = pane.children(|ui| {
                self.tree_inspector(
                    ui,
                    session,
                    source,
                    index,
                    node,
                    skills.get(&node.id).copied(),
                    writable,
                )
            });
            if !wide && self.position {
                draw(self, ui, session);
            }
            action
        });
        if let Some(Action::Skill(path)) = &action
            && let Some(node) = nodes.iter().position(|node| {
                skills
                    .get(&node.id)
                    .is_some_and(|entry| &entry.path == path)
            })
        {
            self.select_tree_node(node);
            self.canvas.locate = true;
            return None;
        }
        action
    }

    fn select_tree_node(&mut self, index: usize) {
        self.location.selected = index;
        self.position = false;
    }

    fn position_page(&mut self, index: usize, node: &SkillNode) -> &mut FormPage {
        self.form
            .activate(self.canvas.position_key(index, node.id), node.fields.iter());
        self.form
            .pages
            .get_mut(&self.form.key)
            .expect("activated coordinate form")
    }

    fn position_preview(&mut self, node: &SkillNode) -> Position {
        if self.position {
            let page = self.position_page(self.location.selected, node);
            if !page.conflict
                && let [x, y] = page.values.as_slice()
                && let (Ok(x), Ok(y)) = (x.trim().parse(), y.trim().parse())
            {
                return (x, y);
            }
        }
        (node.x, node.y)
    }

    fn update_drag(
        &mut self,
        ui: &mut Ui<'_>,
        nodes: &[SkillNode],
        scale: f32,
        writable: bool,
    ) -> Option<(usize, Position)> {
        let drag = self.canvas.drag.take()?;
        let input = ui.input();
        if input.cancel
            || input.secondary
            || (!input.down && !input.released)
            || input.keys.contains(&cpui::Key::Escape)
        {
            return None;
        }
        let pointer = input.pointer?;
        if input.down {
            self.canvas.drag = Some(drag);
        }
        match drag {
            Drag::Pan { start, pan } => {
                self.canvas.pan = (pan.0 + pointer.0 - start.0, pan.1 + pointer.1 - start.1);
                None
            }
            Drag::Node {
                start,
                index,
                origin,
            } => {
                let node = nodes.get(index)?;
                let delta = (pointer.0 - start.0, pointer.1 - start.1);
                if !writable || delta.0.hypot(delta.1) < 4.0 {
                    return None;
                }
                let pos = shifted(node, origin, delta, scale);
                if input.released && pos != origin {
                    self.location.selected = index;
                    self.position = true;
                    let page = self.position_page(index, node);
                    if !page.conflict && page.values.len() == 2 {
                        page.values = vec![pos.0.to_string(), pos.1.to_string()];
                    }
                    ui.request_repaint();
                }
                Some((index, pos))
            }
        }
    }

    fn tree_nodes(
        &mut self,
        ui: &mut Ui<'_>,
        session: &mut WorkspaceSession,
        index: &GameIndex,
        nodes: &[SkillNode],
        skills: &HashMap<i32, &Entry>,
        writable: bool,
    ) {
        let layout = Layout::new(nodes);
        let theme = ui.theme();
        let base = theme.text_scale.max(1.0);
        let width = ui.available_width().max(1.0);
        // A fixed canvas width would feed the first (window-wide) measurement
        // back into the scroll container and push the inspector off screen.
        let height = (ui.window_size().1 - 288.0 * base).clamp(176.0, 780.0);
        let fit = (layout.fit((width, height)) / base).min(1.0);
        let scale = self.canvas.toolbar(ui, fit) * base;
        let drag = self.update_drag(ui, nodes, scale, writable);
        let focus = drag.map_or(self.location.selected, |d| d.0);
        let node = &nodes[focus];
        let pos = drag.map_or_else(|| self.position_preview(node), |d| d.1);
        let mut centers = layout.centers;
        let units = if node.pixels { CELL as f32 } else { 1.0 };
        centers[focus].0 += (i64::from(pos.0) - i64::from(node.x)) as f32 * PITCH.0 / units;
        centers[focus].1 += (i64::from(pos.1) - i64::from(node.y)) as f32 * PITCH.1 / units;
        if std::mem::take(&mut self.canvas.locate) {
            self.canvas.pan = (-centers[focus].0 * scale, -centers[focus].1 * scale);
        }
        for point in &mut centers {
            point.0 = width * 0.5 + self.canvas.pan.0 + point.0 * scale;
            point.1 = height * 0.5 + self.canvas.pan.1 + point.1 * scale;
        }
        let info = |id| {
            skills
                .get(&id)
                .and_then(|entry| index.skill_info.get(&entry.path))
        };
        let by_id: HashMap<_, _> = nodes.iter().enumerate().map(|(i, n)| (n.id, i)).collect();
        let mut edges = Vec::new();
        let mut related = vec![false; nodes.len()];
        for (to, node) in nodes.iter().enumerate() {
            if let Some(skill) = info(node.id) {
                for &(id, rank) in &skill.learning.prerequisite {
                    if let Some(&from) = by_id.get(&id).filter(|&&from| from != to) {
                        let active = from == focus || to == focus;
                        related[from] |= active;
                        related[to] |= active;
                        edges.push((from, to, rank, active));
                    }
                }
            }
        }
        let context = self.skill_context();
        let level = self.preview_level();
        let labels = scale >= 0.72;
        let icon = (if labels { 34.0 } else { 64.0 }) * scale;
        let tile = if labels {
            (TILE.0 * scale, TILE.1 * scale)
        } else {
            (icon, icon)
        };
        let tile_theme = cpui::Theme {
            control_height_lg: icon,
            font_size: (icon * 0.72 - 2.0).max(1.0),
            font_size_sm: theme.font_size_sm * scale / base,
            ..theme
        };
        ui.column()
            .w_fill()
            .min_w(0)
            .h(height)
            .rounded_md()
            .bg_surface()
            .overflow_hidden()
            .children(|ui| {
                let response = ui
                    .canvas(cpui::Sizing::FILL, height)
                    .aria_label("技能树画布")
                    .paint(|p| {
                        for highlight in [false, true] {
                            for &(from, to, rank, active) in &edges {
                                if highlight == active {
                                    connection(p, centers[from], centers[to], tile, rank, active);
                                }
                            }
                        }
                    });
                if response.hovered() {
                    ui.set_cursor(CursorIcon::Grab);
                }
                if response.pressed()
                    && ui.input().pressed
                    && let Some(start) = ui.input().pointer
                {
                    self.canvas.drag = Some(Drag::Pan {
                        start,
                        pan: self.canvas.pan,
                    });
                }
                for i in (0..nodes.len()).filter(|&i| i != focus).chain([focus]) {
                    let (cx, cy) = centers[i];
                    let (x, y) = (cx - tile.0 * 0.5, cy - tile.1 * 0.5);
                    if x + tile.0 < 0.0 || y + tile.1 < 0.0 || x >= width || y >= height {
                        continue;
                    }
                    let node = &nodes[i];
                    let id = node.id;
                    let preview = info(id);
                    let label =
                        preview.map_or_else(|| format!("技能 #{id}"), |skill| skill.name.clone());
                    let bitmap = preview
                        .and_then(|s| s.icon.as_ref())
                        .and_then(|icon| self.bitmap(session, icon));
                    let limits = preview.map(|s| s.learning.limits(context));
                    let event = level.and_then(|level| limits?.rank_starting_at(level));
                    let gate = if limits.is_some_and(|l| l.cap == Some(0)) {
                        "此阶段不可学".into()
                    } else {
                        limits
                            .and_then(|l| l.level_for_rank(1))
                            .map_or_else(|| "等级未知".into(), |l| format!("角色 Lv.{l}"))
                    };
                    let origin = if i == focus { pos } else { (node.x, node.y) };
                    let unit = if node.pixels { "像素" } else { "列 / 行" };
                    let mut tip = format!(
                        "{label} · #{id} · {gate}\n{unit}：{}，{}",
                        origin.0, origin.1
                    );
                    if let Some(preview) = preview {
                        for &(required, rank) in &preview.learning.prerequisite {
                            let name = info(required).map_or("技能", |s| &s.name);
                            tip.push_str(&format!("\n前置：{name} #{required} · Lv.{rank}"));
                        }
                    }
                    if writable {
                        tip.push_str("\n拖动预览位置，应用修改后写入");
                    }
                    let active = i == focus;
                    let bg = if active {
                        theme.surface.mix(theme.accent, 0.18)
                    } else {
                        theme.surface
                    };
                    let border = if active || related[i] {
                        theme.accent
                    } else {
                        theme.border
                    };
                    let style = Style::column()
                        .absolute()
                        .left(x)
                        .top(y)
                        .size(tile.0, tile.1)
                        .center()
                        .rounded(6)
                        .bg(bg)
                        .border(if active { 2 } else { 1 }, border)
                        .overflow_hidden();
                    let (button, card) = ui.key(i, |ui| {
                        ui.with_theme(tile_theme, |ui| {
                            ui.container(style)
                                .hover(|s| s.bg(theme.muted))
                                .children_with_response(|ui| {
                                    let button =
                                        ui.button(&label).large().tooltip(&tip).icon_only();
                                    let button = if active {
                                        button.primary()
                                    } else {
                                        button.outline()
                                    };
                                    let button = if let Some(bitmap) = &bitmap {
                                        button.icon(bitmap).response()
                                    } else {
                                        button.icon(IconName::Image).response()
                                    };
                                    if labels {
                                        ui.text(&label).text_sm().truncate();
                                        if let Some(rank) = event {
                                            ui.text(format!("Lv.{rank} 门槛"))
                                                .text_sm()
                                                .text_color(theme.success)
                                                .truncate();
                                        } else {
                                            ui.text(&gate).text_sm().muted().truncate();
                                        }
                                    }
                                    button
                                })
                        })
                    });
                    if !button.hovered() {
                        ui.tooltip(&card, &tip);
                    }
                    if card.pressed()
                        && ui.input().pressed
                        && writable
                        && let Some(start) = ui.input().pointer
                    {
                        self.canvas.drag = Some(Drag::Node {
                            start,
                            index: i,
                            origin,
                        });
                    }
                    if drag.is_none() && (button.clicked() || card.clicked()) {
                        self.select_tree_node(i);
                        ui.request_repaint();
                    }
                }
            });
        if drag.is_some() {
            ui.text(format!("位置预览 · ({}, {})", pos.0, pos.1))
                .text_sm();
        } else {
            ui.text(if writable {
                "拖动空白处平移 · 拖动技能预览位置"
            } else {
                "拖动空白处平移 · 点选技能查看详情"
            })
            .text_sm()
            .muted();
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn tree_inspector(
        &mut self,
        ui: &mut Ui<'_>,
        session: &mut WorkspaceSession,
        source: &Arc<RwLock<Source>>,
        index: &GameIndex,
        node: &SkillNode,
        entry: Option<&Entry>,
        writable: bool,
    ) -> Option<Action> {
        let mut action = None;
        ui.row().w_fill().items_center().gap(4).children(|ui| {
            if let Some(entry) = entry
                && ui
                    .button("技能脚本")
                    .small()
                    .ghost()
                    .tooltip(&entry.path)
                    .clicked()
            {
                action = Some(Action::Source(entry.path.clone()));
            }
            ui.spacer();
            if ui
                .button(if self.position {
                    "返回技能参数"
                } else {
                    "调整位置"
                })
                .small()
                .ghost()
                .clicked()
            {
                self.position = !self.position;
                self.canvas.details = !self.position;
            }
        });
        if self.position {
            let label = entry
                .and_then(|entry| index.skill_info.get(&entry.path))
                .map_or("技能位置", |skill| &skill.name);
            ui.heading(label);
            let page = self.position_page(self.location.selected, node);
            if page.changed() && !page.conflict {
                ui.text(format!(
                    "位置预览 · 原位置 ({}, {}) · 应用后写入",
                    node.x, node.y
                ))
                .text_sm()
                .muted();
            }
            self.form.fields(ui, writable);
            return self.form.actions(ui, writable).or(action);
        }
        let Some(entry) = entry else {
            ui.heading(format!("技能 #{}", node.id));
            ui.text("此节点未关联到可读取的技能脚本").muted().text_sm();
            return action;
        };
        if entry.path != self.inline_path {
            self.inline_path.clone_from(&entry.path);
            self.inline_skill = None;
            self.combat = false;
            self.skill_group = 0;
            self.skill_level = None;
        }
        if self.inline_skill.is_none()
            && let Ok(guard) = source.try_read()
        {
            self.inline_skill = Some(Document::load(&guard, &entry.path, View::Skill));
        }
        let doc = self.inline_skill.take();
        if let Some(Ok(doc)) = &doc {
            action = self
                .skill_detail(ui, session, index, doc, writable && doc.editable)
                .or(action);
        } else if let Some(Err(err)) = &doc {
            ui.text(err).muted();
        }
        self.inline_skill = doc;
        action
    }
}

// The shared arrow painter expects the original 34px icon and its two lines of
// text. Move its anchors to the actual card edges, including in icon-only mode.
fn connection(
    p: &mut Painter<'_>,
    mut from: Point,
    mut to: Point,
    tile: Point,
    rank: i32,
    active: bool,
) {
    let dx = to.0 - from.0;
    let dy = to.1 - from.1;
    if dy.abs() < tile.1 {
        from.0 += dx.signum() * (tile.0 * 0.5 - 17.0);
        to.0 -= dx.signum() * (tile.0 * 0.5 - 17.0);
    } else if dy > 0.0 {
        from.1 += tile.1 * 0.5 - 54.0;
        to.1 -= tile.1 * 0.5 - 17.0;
    } else {
        from.1 -= tile.1 * 0.5 - 17.0;
        to.1 += tile.1 * 0.5 - 54.0;
    }
    skill_learning::paint_arrow(p, from, to, rank, active);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::{
        archive::{classic::ClassicPack, crypto::CLASSIC_XOR_KEY},
        text::TextEncoding,
    };
    use crate::service::UserPrefs;
    use cpui::{Context, Offscreen, TextScale};

    const TREE: &str = "clientonly/skilltree/fighter_sp.co";

    #[test]
    fn position_drafts_do_not_follow_reused_branch_or_node_ordinals() {
        let source = Source::Classic(ClassicPack::from_memory_files(
            b"tree".to_vec(),
            1,
            CLASSIC_XOR_KEY,
            TextEncoding::UTF8,
            &[(TREE, b"[character job]\n`[fighter]` `striker`\n[skill info]\n[index]\n4\n[cell pos]\n1 2\n[/skill info]\n[/character job]\n")],
        ));
        let Detail::Tree(tree) = Document::load(&source, TREE, View::Tree).unwrap().detail else {
            unreachable!()
        };
        let mut node = tree.variants[0].nodes[0].clone();
        let mut ui = GameDataUi::default();
        ui.canvas.path = TREE.into();
        ui.canvas.branch_name = "striker".into();
        ui.position_page(0, &node).values[0] = "9".into();
        let stamp = ui.draft_stamp();
        node.id = 5;
        assert_eq!(ui.position_page(0, &node).values[0], "1");
        node.id = 4;
        ui.canvas.branch_name = "other".into();
        assert_eq!(ui.position_page(0, &node).values[0], "1");
        ui.canvas.branch_name = "striker".into();
        assert_eq!(ui.position_page(0, &node).values[0], "9");
        assert_eq!(ui.draft_stamp(), stamp);
    }

    #[test]
    fn layout_and_drag_use_the_same_units_at_any_zoom() {
        let grid = SkillNode {
            id: 1,
            x: 1,
            y: 2,
            pixels: false,
            fields: vec![],
        };
        let pixel = SkillNode {
            id: 2,
            x: 47,
            y: 94,
            pixels: true,
            fields: vec![],
        };
        let layout = Layout::new(&[grid.clone(), pixel.clone()]);
        assert!(layout.centers[1].1 - layout.centers[0].1 >= TILE.1);
        let fit = layout.fit((600.0, 180.0));
        assert!(layout.size.1 * fit <= 180.0);
        for scale in [0.25, 1.0, 1.5, 2.0] {
            let d = (PITCH.0 * scale, -PITCH.1 * scale);
            assert_eq!(shifted(&grid, (1, 2), d, scale), (2, 1));
            assert_eq!(shifted(&pixel, (47, 94), d, scale), (94, 47));
            assert_eq!(shifted(&grid, (255, 0), d, scale), (255, 0));
            assert_eq!(shifted(&pixel, (9999, 1), d, scale), (10000, 0));
        }
    }

    fn bounds(ctx: &Context, label: &str) -> cpui::accesskit::Rect {
        ctx.accessibility()
            .nodes
            .iter()
            .find_map(|(_, node)| {
                (node.label() == Some(label))
                    .then(|| node.bounds())
                    .flatten()
            })
            .unwrap_or_else(|| panic!("missing {label}"))
    }

    fn gesture(
        ctx: &mut Context,
        target: &mut Offscreen,
        app: &mut AradForgeApp,
        start: Point,
        delta: Point,
    ) {
        ctx.input.pointer = Some(start);
        ctx.frame(target, app);
        ctx.input.pressed = true;
        ctx.input.down = true;
        ctx.frame(target, app);
        ctx.input.pointer = Some((start.0 + delta.0, start.1 + delta.1));
        ctx.frame(target, app);
        ctx.input.down = false;
        ctx.input.released = true;
        ctx.frame(target, app);
        ctx.frame(target, app);
    }

    #[test]
    fn narrow_canvas_drag_previews_until_the_position_form_is_applied() {
        let source = Source::Classic(ClassicPack::from_memory_files(b"skill-canvas".to_vec(), 1, CLASSIC_XOR_KEY, TextEncoding::UTF8, &[
            ("skill/fighterskill.lst", b"4\t`fighter/first.skl`\n5\t`fighter/next.skl`\n"),
            ("skill/fighter/first.skl", b"[name]\n`First`\n[required level]\n5\n"),
            ("skill/fighter/next.skl", b"[name]\n`Next`\n[pre required skill]\n4\t2\n"),
            (TREE, b"[character job]\n`[fighter]`\n`striker`\n[skill info]\n[index]\n4\n[cell pos]\n1\t2\n[/skill info]\n[skill info]\n[index]\n5\n[cell pos]\n2\t3\n[/skill info]\n[/character job]\n"),
        ]));
        let index = GameIndex::build(&source);
        let mut app = AradForgeApp::with_prefs(UserPrefs::default());
        app.load_source_sync(source);
        app.game_data.index = Some(index);
        app.game_data.open = true;
        app.game_data.location.mode = 2;
        app.game_data.location.skill_view = 1;
        let mut ctx = Context::new(app.current_cpui_theme());
        let mut target = Offscreen::new(960.0, 620.0, 1.0).unwrap();
        ctx.frame(&mut target, &mut app);
        ctx.set_text_scale(TextScale::Fixed(1.5));
        for _ in 0..3 {
            ctx.frame(&mut target, &mut app);
        }
        let center = |ctx: &Context, name| {
            let r = bounds(ctx, name);
            (((r.x0 + r.x1) * 0.5) as f32, ((r.y0 + r.y1) * 0.5) as f32)
        };
        for label in [
            "技能详情",
            "调整位置",
            "适应窗口",
            "技能树画布",
            "First",
            "Next",
        ] {
            let r = bounds(&ctx, label);
            assert!(
                r.x0 >= 0.0 && r.x1 <= 960.0 && r.y0 >= 0.0 && r.y1 <= 620.0,
                "{label}: {r:?}"
            );
        }
        let viewport = bounds(&ctx, "技能树画布");
        gesture(
            &mut ctx,
            &mut target,
            &mut app,
            (viewport.x0 as f32 + 12.0, viewport.y0 as f32 + 12.0),
            (20.0, 10.0),
        );
        assert_eq!(app.game_data.canvas.pan, (20.0, 10.0));
        let fit = center(&ctx, "适应窗口");
        gesture(&mut ctx, &mut target, &mut app, fit, (0.0, 0.0));
        assert_eq!(app.game_data.canvas.pan, (0.0, 0.0));
        let first = center(&ctx, "First");
        let dx = center(&ctx, "Next").0 - first.0;
        let cursor = app.session.history.cursor;
        gesture(&mut ctx, &mut target, &mut app, first, (dx, 0.0));
        assert!(app.game_data.position);
        assert_eq!(app.session.history.cursor, cursor);
        assert_eq!(
            app.game_data.form.pages[&app.game_data.form.key].values,
            ["2", "2"]
        );
        let apply = center(&ctx, "应用修改");
        assert!(apply.1 < 620.0, "apply outside viewport: {apply:?}");
        gesture(&mut ctx, &mut target, &mut app, apply, (0.0, 0.0));
        assert_eq!(app.session.history.cursor, cursor + 1);
        let guard = app.session.source.as_ref().unwrap().read().unwrap();
        let doc = Document::load(&guard, TREE, View::Tree).unwrap();
        let Detail::Tree(tree) = doc.detail else {
            panic!("expected tree")
        };
        let nodes = &tree.variants[0].nodes;
        assert_eq!((nodes[0].x, nodes[0].y), (2, 2));
        assert_eq!((nodes[1].x, nodes[1].y), (2, 3));
    }
}

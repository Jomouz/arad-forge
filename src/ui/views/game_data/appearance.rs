// SPDX-License-Identifier: GPL-3.0-only
//! Only the current group is retained. Decode NPKs outside the source lock and
//! away from the UI thread, including cold pack-index lookups.
use super::{Action, GameDataUi, list_button, preview_bitmap};
use crate::{
    core::game_data::{GameIndex, Item, Reference, ReferenceKind, Visual},
    service::WorkspaceSession,
    ui::views::thumbnail::scaled_thumbnail,
};
use cpui::{Bitmap, IconName, Scrollbar, Ui};
use std::{
    sync::{Arc, mpsc},
    time::Duration,
};

#[derive(Default)]
pub(super) struct Cache(Option<Snapshot>);

#[derive(PartialEq)]
enum Key {
    Reference(Reference),
    Item(String),
}

struct Snapshot {
    key: Key,
    revision: u64,
    view: Arc<Visual>,
    pending: Option<mpsc::Receiver<Images>>,
    images: Images,
    expanded: bool,
    media_revision: u64,
    autoplay: bool,
}

#[derive(Default)]
struct Images {
    icons: Vec<Option<Bitmap>>,
    outfit: Option<(Bitmap, String)>,
}

impl Cache {
    fn show(
        &mut self,
        ui: &mut Ui<'_>,
        session: &WorkspaceSession,
        key: Key,
        build: impl FnOnce(&crate::core::archive::Source) -> Visual,
        selected: Option<i32>,
        compact: bool,
    ) -> Option<String> {
        let revision = session.history.revision();
        let media_revision = session.media.pin_revision();
        if self.0.as_ref().is_none_or(|s| {
            s.key != key || s.revision != revision || s.media_revision != media_revision
        }) {
            let source = session.source.as_ref()?;
            let Ok(guard) = source.try_read() else {
                ui.text("正在读取脚本…").muted();
                ui.request_repaint_after(Duration::from_millis(50));
                return None;
            };
            let view = Arc::new(build(&guard));
            drop(guard);
            let has_media = view.outfit.is_some() || view.rows.iter().any(|row| row.icon.is_some());
            let pending = session.media.packs().filter(|_| has_media).map(|packs| {
                let (tx, rx) = mpsc::channel();
                let packs = Arc::clone(packs);
                let data = Arc::clone(&view);
                let waker = ui.waker();
                rayon::spawn(move || {
                    let active = || Arc::strong_count(&data) > 1;
                    let mut images = Images::default();
                    for row in &data.rows {
                        if !active() {
                            return;
                        }
                        images.icons.push(
                            row.icon
                                .as_ref()
                                .and_then(|icon| icon.decode_while(&packs, Some(&active)))
                                .and_then(|image| scaled_thumbnail(image, 192, active)),
                        );
                    }
                    if !active() {
                        return;
                    }
                    if let Some(outfit) = &data.outfit
                        && let Some(img) = outfit.render_while(&packs, &active)
                    {
                        let label = format!("待机示意 · {}/{} 层", img.layers, img.expected);
                        images.outfit =
                            Bitmap::from_rgba(img.width, img.height, img.rgba).map(|b| (b, label));
                    }
                    if tx.send(images).is_ok() {
                        waker.wake();
                    }
                });
                rx
            });
            self.0 = Some(Snapshot {
                key,
                revision,
                view,
                pending,
                images: Images::default(),
                expanded: false,
                media_revision,
                autoplay: !compact,
            });
        }
        let snapshot = self.0.as_mut()?;
        if let Some(rx) = &snapshot.pending {
            match rx.try_recv() {
                Ok(images) => {
                    snapshot.images = images;
                    snapshot.pending = None;
                }
                Err(mpsc::TryRecvError::Disconnected) => snapshot.pending = None,
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }
        let mounted = session.media.packs().is_some();
        let target = snapshot.draw(ui, selected, compact, mounted);
        if mounted
            && snapshot.autoplay
            && matches!(&snapshot.key, Key::Reference(r) if r.kind == ReferenceKind::Npc)
        {
            snapshot.autoplay = false;
            return target.or_else(|| {
                snapshot
                    .view
                    .rows
                    .iter()
                    .filter_map(|row| row.path.as_ref())
                    .find(|path| path.ends_with(".ani"))
                    .cloned()
            });
        }
        target
    }

    pub(super) fn item(
        &mut self,
        ui: &mut Ui<'_>,
        session: &WorkspaceSession,
        index: &GameIndex,
        path: &str,
        item: &Item,
    ) -> Option<String> {
        self.show(
            ui,
            session,
            Key::Item(path.into()),
            |source| {
                if let Some(set) = item.set.as_deref() {
                    Visual::for_set(source, index, path, set)
                } else if let Some(psi) = item.part_set_index {
                    Visual::for_part_set(source, index, path, psi, item.is_avatar)
                } else {
                    Visual::single_avatar(source, path)
                }
            },
            None,
            false,
        )
    }
}

impl Snapshot {
    fn draw(
        &mut self,
        ui: &mut Ui<'_>,
        selected: Option<i32>,
        compact: bool,
        mounted: bool,
    ) -> Option<String> {
        let view = &self.view;
        let theme = ui.theme();
        let mut target = None;
        ui.row().w_fill().items_center().gap(8).children(|ui| {
            ui.text(&view.title)
                .font_semibold()
                .truncate()
                .tooltip(&view.title);
            ui.spacer();
            if let Some(id) = selected {
                ui.text(format!("#{id}"))
                    .mono()
                    .text_sm()
                    .text_color(theme.accent);
            }
        });
        if let Some(msg) = &view.warning {
            ui.text(msg).text_sm().text_color(theme.warning);
        }
        let align_item_icons = mounted
            && matches!(self.key, Key::Item(_))
            && view.rows.iter().any(|row| row.icon.is_some());
        if !mounted {
            ui.text("未挂载 ImagePacks2 · 仅显示脚本信息")
                .text_sm()
                .muted();
        } else if self.pending.is_some() && (!align_item_icons || view.outfit.is_some()) {
            ui.text("正在读取图像…").text_sm().muted();
        } else if let Some((bmp, label)) = &self.images.outfit {
            ui.row().w_fill().gap(16).items_center().children(|ui| {
                preview_bitmap(ui, bmp, if compact { 116.0 } else { 180.0 }, "时装待机预览");
                ui.text(label).text_sm().muted();
            });
        } else if view.outfit.is_some() {
            ui.text("未找到匹配的待机图层").muted().text_sm();
        }
        const ITEM_ICON_EDGE: u32 = 32;
        for (i, row) in view.rows.iter().enumerate() {
            let current = matches!(&self.key, Key::Item(path) if row.path.as_ref()==Some(path));
            let active = current || (selected.is_some() && selected == row.id);
            let label = row
                .id
                .map_or_else(|| row.name.clone(), |id| format!("{id} · {}", row.name));
            let icon = self.images.icons.get(i).and_then(Option::as_ref);
            ui.key(i, |ui| {
                ui.row().w_fill().items_center().gap(8).children(|ui| {
                    if align_item_icons {
                        ui.row()
                            .size(ITEM_ICON_EDGE, ITEM_ICON_EDGE)
                            .min_w(ITEM_ICON_EDGE)
                            .justify_center()
                            .items_center()
                            .children(|ui| {
                                if let Some(icon) = icon {
                                    preview_bitmap(ui, icon, ITEM_ICON_EDGE as f32, &row.name);
                                } else if row.icon.is_some() {
                                    let (symbol, color, status) = if self.pending.is_some() {
                                        (IconName::Image, theme.muted_foreground, "正在读取图像")
                                    } else {
                                        (IconName::Warning, theme.warning, "图像不可用")
                                    };
                                    ui.icon(symbol)
                                        .size(16)
                                        .text_color(color)
                                        .aria_label(format_args!("{}：{status}", row.name))
                                        .tooltip(status);
                                }
                            });
                    } else if let Some(icon) = icon {
                        let edge = if row.id.is_some() {
                            ITEM_ICON_EDGE as f32
                        } else if compact {
                            56.0
                        } else {
                            // Tiny popup faces are intentionally pixel-sized.
                            (icon.size().0.max(icon.size().1) as f32 * 2.0).min(148.0)
                        };
                        if matches!(&self.key, Key::Reference(r) if r.kind == ReferenceKind::Npc) {
                            ui.row()
                                .bg(crate::ui::views::media::gray_matte())
                                .p(5)
                                .rounded(4)
                                .children(|ui| {
                                    preview_bitmap(ui, icon, edge, &row.name);
                                });
                        } else {
                            preview_bitmap(ui, icon, edge, &row.name);
                        }
                    }
                    ui.column().w_fill().min_w(0).gap(2).children(|ui| {
                        {
                            let title = ui.text(&label).text_sm().truncate().tooltip(&label);
                            if active {
                                title.text_color(theme.accent).font_semibold();
                            }
                        }
                        if !row.detail.is_empty() {
                            ui.text(&row.detail)
                                .text_sm()
                                .muted()
                                .truncate()
                                .tooltip(&row.detail);
                        }
                        if !align_item_icons
                            && mounted
                            && self.pending.is_none()
                            && row.icon.is_some()
                            && icon.is_none()
                        {
                            ui.text("图像不可用").muted().text_sm();
                        }
                    });
                    if current {
                        ui.text("当前").text_sm().muted();
                    } else if let Some(path) = &row.path
                        && ui
                            .button(if path.ends_with(".ani") {
                                "播放"
                            } else if compact || path.ends_with(".npc") {
                                "脚本"
                            } else {
                                "查看"
                            })
                            .small()
                            .ghost()
                            .tooltip(path)
                            .clicked()
                    {
                        target = Some(path.clone());
                    }
                })
            });
        }
        if !view.formatted_bonuses.is_empty() {
            ui.column().w_fill().gap(6).children(|ui| {
                for (group, lines) in &view.formatted_bonuses {
                    ui.text(group).text_sm().font_semibold();
                    for line in lines {
                        ui.text(format!("• {line}")).text_sm().w_fill();
                    }
                }
            });
        }
        if !view.bonuses.is_empty() {
            if ui
                .button(if self.expanded {
                    "收起原始套装属性"
                } else {
                    "查看原始套装属性"
                })
                .small()
                .ghost()
                .clicked()
            {
                self.expanded = !self.expanded;
            }
            if self.expanded {
                for bonus in &view.bonuses {
                    ui.text(bonus).text_sm().w_fill().muted();
                }
            }
        }
        target
    }
}

impl GameDataUi {
    /// The background catalog may not be ready on the first Ctrl-click.
    /// Never complete the jump in a different buffer or after an edit.
    pub(crate) fn reference_jump(
        &mut self,
        ui: &mut Ui<'_>,
        session: &WorkspaceSession,
        link: Option<Reference>,
        version: u64,
        idle: bool,
    ) -> Option<String> {
        let initial = link.is_some();
        let (stamp, link) = link
            .map(|r| (version, r))
            .or_else(|| self.pending_reference.take())?;
        self.pending_reference = None;
        if version != stamp
            || !session
                .selected_path
                .as_deref()
                .is_some_and(|p| link.accepts(p))
        {
            return None;
        }
        if let Some(index) = self.ensure_index(session, ui, idle) {
            if let Some(path) = link.target(index) {
                return Some(path.into());
            }
            ui.toast(format!("未登记的编号：{}", link.id));
        } else if self.pending.is_some() {
            if initial {
                ui.toast("正在建立脚本索引…");
            }
            self.pending_reference = Some((stamp, link));
        } else {
            ui.toast("脚本索引暂不可用");
        }
        None
    }

    pub(crate) fn reference_card(
        &mut self,
        ui: &mut Ui<'_>,
        session: &WorkspaceSession,
        link: &Reference,
        idle: bool,
    ) -> Option<String> {
        self.ensure_index(session, ui, idle);
        let Some(index) = self.index.as_ref() else {
            ui.text(if self.index_failed {
                "读取脚本索引失败"
            } else if self.pending.is_some() {
                "正在建立脚本索引…"
            } else {
                "等待封包操作完成…"
            })
            .text_sm()
            .muted();
            return None;
        };
        self.hover_visual.show(
            ui,
            session,
            Key::Reference(link.clone()),
            |s| Visual::for_reference(s, index, link),
            Some(link.id),
            true,
        )
    }

    pub(super) fn npc_browser(
        &mut self,
        ui: &mut Ui<'_>,
        session: &WorkspaceSession,
        index: &GameIndex,
    ) -> Option<Action> {
        let mut action = None;
        ui.row().fill().min_h(0).gap(16).children(|ui| {
            ui.column()
                .w(236)
                .h_fill()
                .min_h(0)
                .gap(8)
                .p(12)
                .rounded_md()
                .bg_surface()
                .children(|ui| {
                    let label = "搜索 NPC 名称、编号或脚本";
                    super::browser_search(ui, &mut self.location.filter, label);
                    let query = self.location.filter.trim().to_lowercase();
                    let hits: Vec<_> = index
                        .npcs
                        .iter()
                        .filter(|(id, path)| {
                            query.is_empty()
                                || path.contains(&query)
                                || id.to_string().contains(&query)
                                || index
                                    .npc_info
                                    .get(id)
                                    .is_some_and(|n| n.name.to_lowercase().contains(&query))
                        })
                        .collect();
                    if !hits
                        .iter()
                        .any(|(id, _)| Some(**id) == self.location.npc_id)
                    {
                        self.location.npc_id = hits.first().map(|(id, _)| **id);
                    }
                    ui.text(format!("{} 个结果", hits.len())).text_sm().muted();
                    ui.list(hits.len())
                        .row_height(32)
                        .fill()
                        .scrollbar(Scrollbar::Scroll)
                        .show(|ui, i| {
                            let (id, path) = hits[i];
                            let name = index
                                .npc_info
                                .get(id)
                                .map_or(path.as_str(), |npc| npc.name.as_str());
                            if list_button(
                                ui,
                                &format!("{id} · {name}"),
                                path,
                                None,
                                self.location.npc_id == Some(*id),
                            ) {
                                self.location.npc_id = Some(*id);
                            }
                        });
                });
            if let Some(id) = self.location.npc_id {
                let mut nav_back = false;
                let mut nav_fwd = false;
                ui.column().fill().min_w(0).min_h(0).gap(8).children(|ui| {
                    if !self.back.is_empty() || !self.forward.is_empty() {
                        ui.row().w_fill().gap(6).items_center().children(|ui| {
                            if !self.back.is_empty()
                                && ui.button("返回上一个条目").small().ghost().clicked()
                            {
                                nav_back = true;
                            }
                            if !self.forward.is_empty()
                                && ui.button("前进到下一个条目").small().ghost().clicked()
                            {
                                nav_fwd = true;
                            }
                        });
                    }
                    if nav_back || nav_fwd {
                        return;
                    }
                    ui.key(id, |ui| {
                        ui.scroll()
                            .fill()
                            .max_w(720)
                            .min_h(0)
                            .gap(12)
                            .children(|ui| {
                                let key = Key::Reference(Reference::single(ReferenceKind::Npc, id));
                                action = self
                                    .visual
                                    .show(
                                        ui,
                                        session,
                                        key,
                                        |s| Visual::npc(s, index, id),
                                        None,
                                        false,
                                    )
                                    .map(|path| {
                                        if path.ends_with(".ani") {
                                            Action::PlayAni(path)
                                        } else {
                                            Action::Source(path)
                                        }
                                    });
                            })
                    });
                });
                if nav_back && let Some(previous) = self.back.pop() {
                    self.forward
                        .push(std::mem::replace(&mut self.location, previous));
                    self.reset_detail();
                    self.browse_query = None;
                } else if nav_fwd && let Some(next) = self.forward.pop() {
                    self.back.push(std::mem::replace(&mut self.location, next));
                    self.reset_detail();
                    self.browse_query = None;
                }
            } else {
                ui.text("没有匹配的 NPC").muted();
            }
        });
        action
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        core::{
            game_data::{Icon, VisualRow},
            media::encode_rgba_png,
        },
        ui::ThemeId,
    };
    use cpui::{App, Context, Offscreen, TextScale};

    impl App for Snapshot {
        fn ui(&mut self, ui: &mut Ui<'_>) {
            ui.column().w_fill().p(12).gap(6).children(|ui| {
                self.draw(ui, None, false, true);
            });
        }
    }

    #[test]
    fn item_rows_keep_their_positions_when_icons_finish_loading() {
        let output = std::env::var_os("ARAD_FORGE_UI_REVIEW_OUTPUT").map(std::path::PathBuf::from);
        let view = Arc::new(Visual {
            title: "训练者套装".into(),
            rows: ["训练者的长袍", "训练者的手套", "训练者的长靴"]
                .into_iter()
                .enumerate()
                .map(|(i, name)| VisualRow {
                    id: Some(i as i32 + 1),
                    name: name.into(),
                    path: Some(format!("equipment/{i}.equ")),
                    icon: (i < 2).then(|| Icon {
                        path: "sprite/item/test.img".into(),
                        frame: i,
                    }),
                    detail: "防具  Lv.30".into(),
                })
                .collect(),
            ..Visual::default()
        });
        let bitmap = Bitmap::from_rgba(54, 27, [72, 158, 216, 255].repeat(54 * 27)).unwrap();
        for (name, theme, width, scale, text_scale) in [
            ("light", ThemeId::ZedOneLight, 380., 1., 1.),
            ("dark", ThemeId::ZedOneDark, 270., 1.5, 1.25),
        ] {
            let (_tx, rx) = mpsc::channel();
            let mut app = Snapshot {
                key: Key::Item("equipment/0.equ".into()),
                revision: 0,
                view: Arc::clone(&view),
                pending: Some(rx),
                images: Images::default(),
                expanded: false,
                media_revision: 0,
                autoplay: false,
            };
            let mut target = Offscreen::new(width, 224., scale).unwrap();
            let mut ctx = Context::new(theme.cpui_theme(false));
            ctx.set_text_scale(TextScale::Fixed(text_scale));
            let mut positions = None;
            for (state, status) in [
                ("loading", "训练者的手套：正在读取图像"),
                ("loaded", "训练者的手套：图像不可用"),
            ] {
                ctx.frame(&mut target, &mut app);
                let tree = ctx.accessibility();
                let rect = |label: &str| {
                    tree.nodes
                        .iter()
                        .find_map(|(_, node)| {
                            (node.label() == Some(label) || node.value() == Some(label))
                                .then(|| node.bounds())
                                .flatten()
                        })
                        .unwrap_or_else(|| panic!("missing {label}"))
                };
                let rows = ["1 · 训练者的长袍", "2 · 训练者的手套", "3 · 训练者的长靴"].map(rect);
                assert!(rows.iter().all(|r| r.x0 == rows[0].x0));
                assert!(rows.windows(2).all(|r| r[0].y1 < r[1].y0));
                assert!(rect(status).x1 < rows[1].x0);
                assert!(rect("查看").x1 <= f64::from(width));
                if let Some(before) = positions {
                    assert_eq!(rows, before);
                    let icon = rect("训练者的长袍");
                    assert!(icon.x1 < rows[0].x0);
                    assert_eq!((icon.x1 - icon.x0) / (icon.y1 - icon.y0), 2.0);
                }
                positions = Some(rows);
                if let Some(output) = &output {
                    std::fs::create_dir_all(output).unwrap();
                    let shot = target.snapshot();
                    let rgba: Vec<_> = shot
                        .pixels
                        .iter()
                        .flat_map(|&p| [(p >> 16) as u8, (p >> 8) as u8, p as u8, (p >> 24) as u8])
                        .collect();
                    let png = encode_rgba_png(shot.width, shot.height, &rgba).unwrap();
                    std::fs::write(
                        output.join(format!("appearance-rows-{name}-{state}.png")),
                        png,
                    )
                    .unwrap();
                }
                app.pending = None;
                app.images.icons = vec![Some(bitmap.clone()), None, None];
            }
        }
    }
}

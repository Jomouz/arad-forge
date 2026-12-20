// SPDX-License-Identifier: GPL-3.0-only
use super::*;
use crate::core::game_data::usages::Usages;
use std::collections::HashSet;

#[derive(Default)]
pub(super) struct Lookup {
    pending: Option<Job>,
    ready: Option<Usages>,
    expanded: bool,
    failed: bool,
}

struct Job {
    stop: Arc<AtomicBool>,
    receiver: mpsc::Receiver<Usages>,
}
impl Drop for Job {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

impl Lookup {
    pub(super) fn cancel(&mut self) {
        self.pending = None;
        self.expanded = false;
    }

    fn start(&mut self, ui: &mut Ui<'_>, session: &WorkspaceSession, index: &GameIndex) {
        let Some(source) = session.source_clone() else {
            return;
        };
        let cash: HashSet<String> = index.cash_shops.iter().map(|e| e.path.clone()).collect();
        let drops: HashSet<String> = index.drops.iter().cloned().collect();
        let shops: HashSet<String> = index.shops.iter().map(|e| e.path.clone()).collect();
        let (sender, receiver) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let cancelled = stop.clone();
        let wake = ui.waker();
        self.failed = std::thread::Builder::new()
            .name("item-usages".into())
            .spawn(move || {
                let mut data = Usages::default();
                let mut paths = source
                    .read()
                    .unwrap_or_else(|e| e.into_inner())
                    .matching_paths(|p| {
                        p.ends_with(".mob")
                            || p.ends_with(".qst")
                            || p.ends_with(".equ")
                            || p.ends_with(".stk")
                    });
                paths.extend(cash.iter().chain(&drops).chain(&shops).cloned());
                paths.sort_unstable();
                paths.dedup();
                let view_for = |p: &String| {
                    if cash.contains(p) {
                        Some(View::CashShop)
                    } else if drops.contains(p) {
                        Some(View::Drops)
                    } else if p.ends_with(".mob") {
                        None
                    } else if p.ends_with(".qst") {
                        Some(View::Quest)
                    } else if shops.contains(p) || p.ends_with(".shp") {
                        Some(View::Shop)
                    } else {
                        Some(View::Item)
                    }
                };
                let Some(results) = Source::par_map_paths_background(
                    &source,
                    &paths,
                    &cancelled,
                    |_| {},
                    String::as_str,
                    |guard, _, p, raw, dt| {
                        let view = view_for(p);
                        Some((view, Usages::scan_bytes(guard, p, view, raw, dt)))
                    },
                ) else {
                    return;
                };
                let mut seen = vec![false; paths.len()];
                for (idx, (view, res)) in results {
                    seen[idx] = true;
                    data.merge_file(&paths[idx], view, res);
                }
                for (idx, was_seen) in seen.into_iter().enumerate() {
                    if !was_seen {
                        let p = &paths[idx];
                        data.merge_file(p, view_for(p), None);
                    }
                }
                for hits in data.rows.values_mut() {
                    hits.sort_by_key(|h| h.role);
                }
                if sender.send(data).is_ok() {
                    wake.wake();
                }
            })
            .is_err();
        if !self.failed {
            self.pending = Some(Job { stop, receiver });
        }
    }

    pub(super) fn show(
        &mut self,
        ui: &mut Ui<'_>,
        session: &WorkspaceSession,
        index: &GameIndex,
        path: &str,
    ) -> Option<Action> {
        if let Some(job) = &self.pending {
            match job.receiver.try_recv() {
                Ok(data) => {
                    self.ready = Some(data);
                    self.pending = None;
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.failed = true;
                    self.pending = None;
                }
                Err(mpsc::TryRecvError::Empty) => {
                    if ui.button("取消引用扫描").small().clicked() {
                        self.cancel();
                    }
                    ui.request_repaint_after(std::time::Duration::from_millis(300));
                    return None;
                }
            }
        }
        if !self.expanded || self.failed {
            if ui
                .button(if self.failed {
                    "重试引用扫描"
                } else {
                    "查找引用"
                })
                .icon(IconName::Search)
                .small()
                .clicked()
            {
                self.expanded = true;
                if self.ready.is_none() {
                    self.start(ui, session, index);
                }
            }
            return None;
        }
        let data = self.ready.as_ref()?;
        if ui.button("收起引用").small().ghost().clicked() {
            self.expanded = false;
            return None;
        }
        let Some(id) = index.item_by_path(path).and_then(|e| e.id) else {
            ui.text("未登记物品，无法按编号查询").muted();
            return None;
        };
        let hits = data.rows.get(&id).map_or(&[][..], Vec::as_slice);
        ui.text(format!(
            "编号 {id} · {} 条已识别引用 · 跳过 {} 个文件",
            hits.len(),
            data.skipped
        ))
        .muted()
        .text_sm();
        let mut action = None;
        if !hits.is_empty() {
            ui.key(("usages", id), |ui| {
                ui.list(hits.len())
                    .row_height(32)
                    .h(32 * hits.len().min(7))
                    .scrollbar(Scrollbar::Auto)
                    .show(|ui, i| {
                        let h = &hits[i];
                        let p = h.path.as_ref();
                        let mode = match h.view {
                            Some(View::Quest) => Some(6),
                            Some(View::Shop) => Some(0),
                            Some(View::CashShop) => Some(4),
                            Some(View::Item) => Some(3),
                            _ => None,
                        };
                        let fname = short(p);
                        let resolved = match h.view {
                            Some(View::Item) => index
                                .item_by_path(p)
                                .map(|e| entry_label(e, index.item_name(e))),
                            Some(View::Quest) => index
                                .quest_info
                                .get(p)
                                .map(|q| q.name.clone())
                                .filter(|s| !s.is_empty()),
                            Some(View::Shop) => index
                                .shop_info
                                .get(p)
                                .and_then(|s| s.npc)
                                .and_then(|nid| index.npc_name(nid))
                                .map(str::to_owned),
                            None => h.title.as_deref().map(str::to_owned),
                            _ => None,
                        }
                        .filter(|name| name != fname);
                        ui.row().w_fill().gap(6).items_center().children(|ui| {
                            ui.badge(h.role);
                            if ui.button(fname).small().ghost().tooltip(p).clicked() {
                                action = Some(mode.map_or_else(
                                    || Action::Source(p.into()),
                                    |m| Action::Follow(m, p.into()),
                                ));
                            }
                            if let Some(name) = resolved {
                                ui.text(name).text_sm().muted().truncate();
                            }
                            ui.spacer();
                            if ui
                                .button("打开引用脚本")
                                .icon(IconName::FileCode)
                                .icon_only()
                                .small()
                                .tooltip(p)
                                .clicked()
                            {
                                action = Some(Action::Source(p.into()));
                            }
                        });
                    });
            });
        }
        action
    }
}

// SPDX-License-Identifier: GPL-3.0-only
//! Fast navigation over the existing archive tree; no second copy of all paths.
use crate::{
    core::{archive::TreeIndex, game_data::GameIndex},
    ui::{keymap::Command, shell::AradForgeApp},
};
use cpui::{Key, Ui, Window};
use std::time::{Duration, Instant};

const PANEL: &str = "navigation-palette";
const LIMIT: usize = 50;

#[derive(Clone, Copy)]
enum Task {
    Open,
    Files,
    Save,
    Close,
    Compare,
    Batch,
    Verify,
    Left,
    Right,
    Focus,
    Standard,
    Visual,
    OpenInVisual,
    History,
    Bookmarks,
    Ai,
    Diagnostics,
    Theme,
    About,
    Editor(Command),
    Check,
    Locate,
    CloseTab,
    Back,
    Forward,
    ImagePacks,
    ImportNotes(bool),
    ExportNotes(bool),
}

const TASKS: &[(Task, &str)] = &[
    (Task::Files, "快速打开文件 · Ctrl+P"),
    (Task::Open, "打开封包 · Ctrl+O"),
    (Task::Save, "另存 PVF 副本 · Ctrl+Shift+S"),
    (Task::Compare, "对比封包与脚本"),
    (Task::Batch, "批处理工作台（批量修改词条/数值/替换）"),
    (Task::Verify, "校验封包完整性"),
    (Task::Close, "关闭封包"),
    (Task::Editor(Command::Find), "查找文本 · Ctrl+F"),
    (Task::Editor(Command::Replace), "查找与替换 · Ctrl+H"),
    (Task::Editor(Command::GotoLine), "跳转到行 · Ctrl+G"),
    (Task::Editor(Command::GotoSymbol), "跳转到节 · Ctrl+Shift+O"),
    (Task::Visual, "可视化工作台 / 返回脚本"),
    (Task::OpenInVisual, "在可视化工作台打开当前文件"),
    (Task::History, "修改历史"),
    (Task::Bookmarks, "注释书签与设置 · Ctrl+,"),
    (Task::Left, "切换左侧资源栏 · Ctrl+B"),
    (Task::Right, "切换右侧检查器 · Ctrl+Alt+B"),
    (Task::Focus, "专注模式"),
    (Task::Standard, "标准三栏"),
    (Task::Theme, "切换明暗主题 · Ctrl+T"),
    (Task::Ai, "AI 协助与 MCP"),
    (Task::Diagnostics, "诊断日志"),
    (Task::About, "关于 AradForge"),
    (Task::Locate, "在文件树定位当前文件"),
    (Task::Back, "后退 · Alt+Left"),
    (Task::Forward, "前进 · Alt+Right"),
    (Task::CloseTab, "关闭当前标签 · Ctrl+W"),
    (Task::Check, "检查脚本语法、编码与 .lst 注册"),
    (Task::Editor(Command::ApplyEdit), "应用修改到会话 · Ctrl+S"),
    (
        Task::Editor(Command::FormatDocument),
        "格式化缩进 · Shift+Alt+F",
    ),
    (
        Task::Editor(Command::EditTagBookmark),
        "编辑当前标签书签 · Alt+B",
    ),
    (Task::Editor(Command::ToggleComment), "切换行注释 · Ctrl+/"),
    (Task::Editor(Command::DuplicateLine), "复制当前行 · Ctrl+D"),
    (
        Task::Editor(Command::DeleteLine),
        "删除当前行 · Ctrl+Shift+K",
    ),
    (Task::Editor(Command::MoveLineUp), "上移当前行 · Alt+Up"),
    (Task::Editor(Command::MoveLineDown), "下移当前行 · Alt+Down"),
    (Task::Editor(Command::Complete), "代码补全 · Ctrl+Space"),
    (
        Task::Editor(Command::FoldAtCaret),
        "折叠当前节 · Ctrl+Shift+[",
    ),
    (
        Task::Editor(Command::UnfoldAtCaret),
        "展开当前节 · Ctrl+Shift+]",
    ),
    (Task::Editor(Command::FoldAll), "折叠全部 · Ctrl+Alt+["),
    (Task::Editor(Command::UnfoldAll), "展开全部 · Ctrl+Alt+]"),
    (Task::Editor(Command::ZoomIn), "放大编辑器字号 · Ctrl+="),
    (Task::Editor(Command::ZoomOut), "缩小编辑器字号 · Ctrl+-"),
    (Task::Editor(Command::ZoomReset), "重置编辑器字号 · Ctrl+0"),
    (Task::ImagePacks, "指定 ImagePacks2 贴图库目录"),
    (Task::ImportNotes(false), "合并导入注释与配置 JSON"),
    (Task::ImportNotes(true), "覆盖导入注释与配置 JSON"),
    (Task::ExportNotes(false), "导出自定义注释与配置 JSON"),
    (Task::ExportNotes(true), "导出完整 PVF 书签库 JSON"),
];

#[derive(Default)]
pub(crate) struct Palette {
    commands: bool,
    query: String,
    selected: usize,
    keyboard_path: Option<String>,
    search: Search,
}

#[derive(Default)]
struct Search {
    query: String,
    revision: u64,
    // Directory, next file and next subdirectory. Stack depth is bounded by path depth.
    stack: Vec<(String, usize, usize)>,
    item: usize,
    quest: usize,
    npc: usize,
    hits: Vec<Hit>,
}
#[derive(Clone, Copy)]
enum Choice<'a> {
    File(&'a str),
    Command(Task),
}

struct Hit {
    rank: u8,
    path: String,
    title: String,
}

fn score(path: &str, name: &str, query: &str) -> Option<u8> {
    if path == query || name == query {
        Some(0)
    } else if name.starts_with(query) {
        Some(2)
    } else if name.contains(query) {
        Some(3)
    } else if path.contains(query) {
        Some(4)
    } else if query.len() >= 3 && query.is_ascii() && query.len() <= name.len() {
        let mut chars = name.bytes();
        query.bytes().all(|c| chars.any(|b| c == b)).then_some(5)
    } else {
        None
    }
}

// Decimal i32 text fits in eleven bytes, including the sign. A partial ID
// search can visit hundreds of thousands of entries; allocate only for hits.
fn partial_id_rank(id: i32, query: &str) -> Option<u8> {
    use std::io::Write;
    let mut storage = [0u8; 11];
    let mut cursor = std::io::Cursor::new(&mut storage[..]);
    write!(cursor, "{id}").ok()?;
    let end = cursor.position() as usize;
    let digits = std::str::from_utf8(&storage[..end]).ok()?;
    if digits.starts_with(query) {
        Some(1)
    } else {
        digits.contains(query).then_some(3)
    }
}

impl Search {
    fn rows<'a>(&'a self, pinned: Option<&'a str>) -> Vec<(&'a str, Choice<'a>)> {
        let mut rows: Vec<_> = self
            .hits
            .iter()
            .map(|hit| (hit.title.as_str(), Choice::File(hit.path.as_str())))
            .collect();
        // Ranking continues in later frames. An explicit selection can leave
        // the top 50; keep it selectable without displacing the actual hits.
        if let Some(path) = pinned
            && !self.hits.iter().any(|hit| hit.path == path)
        {
            rows.push((path, Choice::File(path)));
        }
        rows
    }

    fn push(hits: &mut Vec<Hit>, rank: u8, path: &str, title: impl FnOnce() -> String) {
        let key = (rank, path.len(), path);
        if hits.len() >= LIMIT
            && hits
                .last()
                .is_some_and(|h| (h.rank, h.path.len(), h.path.as_str()) <= key)
        {
            return;
        }
        if let Some(i) = hits.iter().position(|h| h.path == path) {
            if hits[i].rank <= rank {
                return;
            }
            hits.remove(i);
        }
        let idx = hits.partition_point(|h| (h.rank, h.path.len(), h.path.as_str()) < key);
        hits.insert(
            idx,
            Hit {
                rank,
                path: path.to_owned(),
                title: title(),
            },
        );
        hits.truncate(LIMIT);
    }

    fn scan(&mut self, tree: &TreeIndex, index: Option<&GameIndex>) -> bool {
        let start = Instant::now();
        let q = &self.query;
        let unicode_query = !q.is_ascii();
        // Do not hold the source mutex or let a very broad query stall input.
        while let Some((path, i, j)) = self.stack.last_mut() {
            if !tree.has_dir(path) {
                self.stack.pop();
                continue;
            }
            let total = tree.for_each_dir_file_range(path, *i, *i + 128, |name, full| {
                // Archive keys fold only ASCII. Match Unicode without changing
                // the lookup key, and leave the common ASCII scan allocation-free.
                let rank =
                    if unicode_query && !full.is_ascii() && full.chars().any(char::is_uppercase) {
                        let folded = full.to_lowercase();
                        let file = folded.rsplit('/').next().unwrap_or_default();
                        score(&folded, file, q)
                    } else {
                        score(full, name, q)
                    };
                if let Some(rank) = rank {
                    Self::push(&mut self.hits, rank, full, || full.to_owned());
                }
            });
            let end = (*i + 128).min(total);
            *i = end;
            if end == total {
                if let Some(sub) = tree.dir_subdir_at(path, *j) {
                    *j += 1;
                    let next = if path.is_empty() {
                        sub.to_owned()
                    } else {
                        format!("{path}/{sub}")
                    };
                    self.stack.push((next, 0, 0));
                } else {
                    self.stack.pop();
                }
            }
            if start.elapsed() >= Duration::from_millis(2) {
                break;
            }
        }
        let mut more = !self.stack.is_empty();
        if let Some(index) = index {
            let id = q.parse::<i32>().ok();
            if self.item == 0
                && let Some(number) = id
                && let Some(entry) = index.item(number)
            {
                Self::push(&mut self.hits, 0, &entry.path, || {
                    format!("{number} · {}  —  {}", index.item_name(entry), entry.path)
                });
            }
            while self.item < index.items.len() {
                let i = self.item;
                let e = &index.items[i];
                self.item += 1;
                let name = index.folded_item_name(i);
                let rank = if name == q {
                    Some(0)
                } else if name.contains(q) {
                    Some(1)
                } else if id.is_some() {
                    e.id.filter(|&n| Some(n) != id)
                        .and_then(|n| partial_id_rank(n, q))
                } else {
                    None
                };
                if let Some(rank) = rank {
                    Self::push(&mut self.hits, rank, &e.path, || {
                        format!(
                            "{} · {}  —  {}",
                            e.id.map(|i| i.to_string()).unwrap_or_default(),
                            index.item_name(e),
                            e.path
                        )
                    });
                }
                if self.item.is_multiple_of(128) && start.elapsed() >= Duration::from_millis(3) {
                    break;
                }
            }
            while self.quest < index.quests.len() {
                let i = self.quest;
                let e = &index.quests[i];
                self.quest += 1;
                let info = index.quest_info.get(&e.path);
                let name = info.map_or("", |q| q.name.as_str());
                let rank = if let Some(number) = id
                    && e.id == Some(number)
                {
                    Some(0)
                } else if !name.is_empty() && name.eq_ignore_ascii_case(q) {
                    Some(0)
                } else if !name.is_empty()
                    && (name.contains(q)
                        || (name.chars().any(char::is_uppercase)
                            && name.to_lowercase().contains(q)))
                {
                    Some(1)
                } else if id.is_some() {
                    e.id.and_then(|n| partial_id_rank(n, q))
                } else {
                    None
                };
                if let Some(rank) = rank {
                    Self::push(&mut self.hits, rank, &e.path, || {
                        let id_str = e.id.map_or_else(String::new, |n| format!(" {n}"));
                        let label = if name.is_empty() {
                            e.path.rsplit('/').next().unwrap_or(&e.path)
                        } else {
                            name
                        };
                        format!("任务{id_str} · {label}  —  {}", e.path)
                    });
                }
                if self.quest.is_multiple_of(128) && start.elapsed() >= Duration::from_millis(4) {
                    break;
                }
            }
            if self.npc == 0 && start.elapsed() < Duration::from_millis(5) {
                for (&npc_id, npc_path) in &index.npcs {
                    let npc_name = index.npc_name(npc_id).unwrap_or("");
                    let rank = if id == Some(npc_id)
                        || (!npc_name.is_empty() && npc_name.eq_ignore_ascii_case(q))
                    {
                        Some(0)
                    } else if !npc_name.is_empty()
                        && (npc_name.contains(q)
                            || (npc_name.chars().any(char::is_uppercase)
                                && npc_name.to_lowercase().contains(q)))
                    {
                        Some(1)
                    } else if id.is_some() {
                        partial_id_rank(npc_id, q)
                    } else {
                        None
                    };
                    if let Some(rank) = rank {
                        Self::push(&mut self.hits, rank, npc_path, || {
                            let label = if npc_name.is_empty() {
                                npc_path.rsplit('/').next().unwrap_or(npc_path)
                            } else {
                                npc_name
                            };
                            format!("NPC {npc_id} · {label}  —  {npc_path}")
                        });
                    }
                }
                self.npc = 1;
            }
            more |=
                self.item < index.items.len() || self.quest < index.quests.len() || self.npc == 0;
        }
        more
    }
}

impl AradForgeApp {
    pub(crate) fn open_palette(&mut self, ui: &mut Ui<'_>, commands: bool) {
        if !commands && !self.session.is_open() {
            self.trigger_open_dialog(ui);
            return;
        }
        self.palette = Palette {
            commands,
            ..Default::default()
        };
        ui.open_dialog(PANEL);
    }

    pub(crate) fn navigation_shortcuts(&mut self, ui: &mut Ui<'_>) -> bool {
        if ui.window() != Window::MAIN {
            return false;
        }
        if ui.action(Command::QuickOpen) {
            self.open_palette(ui, false);
        }
        if ui.action(Command::Palette) {
            self.open_palette(ui, true);
        }
        if ui.is_dialog_open(PANEL) {
            return true;
        }
        if ui.action(Command::SaveCopy) {
            self.trigger_save_pvf_dialog(ui);
        }
        false
    }

    pub(crate) fn render_palette(&mut self, ui: &mut Ui<'_>) {
        if !ui.is_dialog_open(PANEL) {
            return;
        }
        let mut task = None;
        let mut path = None;
        let commands = self.palette.commands;
        let document = !self.game_data.open && !self.document_groups.floating_is_active();
        let text = document && self.in_text_view();
        let editable = text && self.session.is_editable_file();
        let can_open_in_visual = self.session.is_open()
            && self.session.source_kind_label != "NPK封包"
            && self
                .session
                .selected_path
                .as_deref()
                .is_some_and(|p| self.game_data.supports_visual_path(p));
        let enabled = |task: Task| match task {
            Task::Open
            | Task::About
            | Task::Ai
            | Task::Diagnostics
            | Task::Bookmarks
            | Task::Theme
            | Task::Left
            | Task::Right
            | Task::Standard
            | Task::Focus
            | Task::ImportNotes(_)
            | Task::ExportNotes(_) => true,
            Task::Save | Task::Batch => self.session.source_can_edit,
            Task::Compare | Task::Visual => {
                self.session.is_open() && self.session.source_kind_label != "NPK封包"
            }
            Task::OpenInVisual => can_open_in_visual,
            Task::CloseTab | Task::Locate => document && self.session.selected_path.is_some(),
            Task::Back => document && !self.session.nav_back.is_empty(),
            Task::Forward => document && !self.session.nav_fwd.is_empty(),
            Task::Editor(Command::ApplyEdit) => editable && self.editor.is_dirty(),
            Task::Editor(
                Command::FormatDocument
                | Command::Replace
                | Command::DeleteLine
                | Command::MoveLineUp
                | Command::MoveLineDown
                | Command::ToggleComment
                | Command::DuplicateLine
                | Command::Complete,
            ) => editable,
            Task::Editor(_) | Task::Check => text,
            _ => self.session.is_open(),
        };
        let state = &mut self.palette;
        ui.dialog(PANEL)
            .title(if commands {
                "命令面板"
            } else {
                "快速打开"
            })
            .children(|ui| {
                ui.column().w_fill().gap(6).children(|ui| {
                    let input = ui
                        .text_input(&mut state.query)
                        .w_fill()
                        .aria_label("快速检索")
                        .placeholder(if commands {
                            "输入命令或快捷键…"
                        } else {
                            "路径、文件名、物品 / 任务 / NPC 名称或 ID…"
                        })
                        .response();
                    ui.focus_on_open(&input);
                    let q = state.query.trim().to_lowercase().replace('\\', "/");
                    let revision = self.session.history.revision();
                    if state.search.query != q || state.search.revision != revision {
                        state.search = Search {
                            query: q.clone(),
                            revision,
                            stack: vec![(String::new(), 0, 0)],
                            ..Default::default()
                        };
                        state.selected = 0;
                        state.keyboard_path = None;
                    }
                    let mut pending = false;
                    let mut loading_items = false;
                    let mut failed_items = false;
                    let down = ui.key_pressed_on(&input, Key::Down);
                    let up = ui.key_pressed_on(&input, Key::Up);
                    let mut rows = Vec::new();
                    if commands {
                        rows.extend(
                            TASKS
                                .iter()
                                .copied()
                                .filter(|(t, label)| {
                                    enabled(*t)
                                        && (label.contains(&q)
                                            || label.to_ascii_lowercase().contains(&q))
                                })
                                .map(|(t, label)| (label, Choice::Command(t))),
                        );
                    } else if q.is_empty() {
                        rows.extend(
                            self.session
                                .open_tabs
                                .iter()
                                .rev()
                                .map(|p| (p.as_str(), Choice::File(p))),
                        );
                    } else if let Some(tree) = &self.session.tree {
                        let items =
                            !q.contains(['/', '.']) && self.session.source_kind_label != "NPK封包";
                        let index = if items {
                            self.game_data.ensure_index(&self.session, ui, true)
                        } else {
                            None
                        };
                        let no_index = items && index.is_none();
                        // Act on the list visible when Enter or an arrow was pressed,
                        // not on an item newly discovered in this very frame.
                        pending = ((down || up || input.submitted())
                            && !state.search.hits.is_empty())
                            || state.search.scan(tree, index);
                        failed_items = no_index && self.game_data.index_failed();
                        loading_items = no_index && !failed_items;
                        if pending {
                            ui.request_repaint();
                        }
                        rows = state.search.rows(state.keyboard_path.as_deref());
                        if let Some(pinned) = state.keyboard_path.as_deref()
                            && let Some(i) = rows.iter().position(
                                |(_, choice)| matches!(choice, Choice::File(p) if *p == pinned),
                            )
                        {
                            state.selected = i;
                        }
                    }
                    let n = rows.len();
                    if n > 0 {
                        state.selected = state.selected.min(n - 1);
                        if down {
                            state.selected = (state.selected + 1) % n;
                        }
                        if up {
                            state.selected = (state.selected + n - 1) % n;
                        }
                        let visible = ((ui.window_size().1 * 0.5
                            / (ui.theme().control_height + 6.0))
                            as usize)
                            .clamp(3, 9);
                        let start = (state.selected + 1).saturating_sub(visible);
                        for (i, &(label, choice)) in
                            rows.iter().enumerate().skip(start).take(visible)
                        {
                            let selected = i == state.selected;
                            let key = match choice {
                                Choice::Command(_) => label,
                                Choice::File(path) => path,
                            };
                            let click = ui.key((commands, key), |ui| {
                                let b = ui.button(label).w_fill().small().tooltip(label);
                                if selected {
                                    b.primary().clicked()
                                } else {
                                    b.ghost().clicked()
                                }
                            });
                            if click || (selected && input.submitted()) {
                                match choice {
                                    Choice::Command(t) => task = Some(t),
                                    Choice::File(p) => path = Some(p.to_owned()),
                                }
                            }
                        }
                        if (down || up)
                            && !q.is_empty()
                            && let Choice::File(p) = rows[state.selected].1
                        {
                            state.keyboard_path = Some(p.to_owned());
                        }
                    } else if !pending {
                        ui.text(if !commands && q.is_empty() {
                            "输入关键词查找封包文件"
                        } else if loading_items {
                            "正在准备物品索引…"
                        } else {
                            "没有匹配项"
                        })
                        .muted();
                    }
                    let hint = if pending {
                        "正在检索…"
                    } else if failed_items {
                        "物品索引失败 · 仅显示路径匹配，可在可视化工作台重试"
                    } else if loading_items {
                        "正在准备物品索引…"
                    } else {
                        "↑ ↓ 选择 · Enter 打开 · Esc 取消"
                    };
                    ui.text(format!(
                        "{} / {}　{hint}",
                        if n == 0 { 0 } else { state.selected + 1 },
                        n
                    ))
                    .muted()
                    .text_sm()
                    .truncate();
                });
            });
        if task.is_some() || path.is_some() {
            ui.close_dialog(PANEL);
            if let Some(path) = path
                && self.session.is_existing_entry(&path)
            {
                if self.game_data.open {
                    self.game_data.close_and_trim(&self.session);
                }
                self.activate_document_tab(&path);
                self.active_tab = 0;
                self.locate_current_file();
            }
            if let Some(task) = task {
                self.run_task(ui, task);
            }
        }
    }

    fn run_task(&mut self, ui: &mut Ui<'_>, task: Task) {
        match task {
            Task::Open => self.trigger_open_dialog(ui),
            Task::Files => self.open_palette(ui, false),
            Task::Save => self.trigger_save_pvf_dialog(ui),
            Task::Close => self.close_session(ui),
            Task::Compare => self.open_compare(ui),
            Task::Batch => self.open_batch_workbench(ui),
            Task::Verify => self.start_verify_background(ui),
            Task::Left => self.toggle_left(ui),
            Task::Right => self.toggle_right(ui),
            Task::Focus => self.set_layout_preset(false, false),
            Task::Standard => self.set_layout_preset(true, true),
            Task::Visual => {
                if self.game_data.open {
                    self.game_data.close_and_trim(&self.session);
                } else {
                    self.game_data.open = true;
                }
            }
            Task::OpenInVisual => {
                if self.has_unapplied_edits() {
                    ui.toast("请先应用或放弃当前脚本修改");
                } else if let Some(path) = self.session.selected_path.clone() {
                    self.game_data.open_path_in_visual(&path);
                }
            }
            Task::History => {
                if self.game_data.open {
                    self.game_data.close_and_trim(&self.session);
                }
                self.show_right = true;
                self.narrow_right = true;
                self.right_tab = 1;
                self.ai.history_ai_only = false;
            }
            Task::Bookmarks => self.open_annotations_studio(ui, 0),
            Task::Ai => self.queue_open_ai_assist_dialog(),
            Task::Diagnostics => self.dialogs.pending_open_diagnostics = true,
            Task::Theme => self.toggle_theme_polarity(),
            Task::About => self.queue_open_about_dialog(),
            Task::Locate => self.locate_current_file(),
            Task::Back => self.nav_go_back(),
            Task::Forward => self.nav_go_forward(),
            Task::CloseTab => {
                if let Some(path) = self.session.selected_path.clone() {
                    self.request_close_tabs(ui, vec![path]);
                }
            }
            Task::Check => self.run_syntax_check(ui),
            Task::ImagePacks => self.trigger_pick_image_packs_dialog(ui),
            Task::ImportNotes(replace) => self.trigger_import_annotations_json(ui, replace),
            Task::ExportNotes(full) => self.trigger_export_annotations_json(ui, full),
            Task::Editor(Command::ApplyEdit) => {
                self.apply_script_edit(ui);
            }
            Task::Editor(Command::FormatDocument) => self.run_safe_format(ui),
            Task::Editor(cmd) => {
                if let Some(c) = cmd.to_editor_cmd() {
                    self.editor.push_cmd(c);
                }
            }
        }
        ui.request_repaint();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keyboard_choice_survives_eviction_from_the_ranked_results() {
        let mut search = Search::default();
        Search::push(&mut search.hits, 5, "selected.str", || "selected".into());
        for id in 0..LIMIT {
            Search::push(&mut search.hits, 1, &format!("{id}.str"), || id.to_string());
        }
        let rows = search.rows(Some("selected.str"));
        assert!(matches!(
            rows.last(),
            Some((_, Choice::File("selected.str")))
        ));
        assert_eq!(search.rows(None).len(), LIMIT);
        assert_eq!(search.rows(Some("0.str")).len(), LIMIT);
    }

    #[test]
    fn partial_ids_include_sign_zero_and_i32_extremes() {
        for id in [i32::MIN, -102, 0, 101, 9012, i32::MAX] {
            let text = id.to_string();
            for q in ["-", "0", "01", "10", "2", "12", "999", text.as_str()] {
                let expected = if text.starts_with(q) {
                    Some(1)
                } else {
                    text.contains(q).then_some(3)
                };
                assert_eq!(partial_id_rank(id, q), expected);
            }
        }
    }

    #[test]
    fn unicode_paths_keep_the_original_key_while_matching_folded_input() {
        let tree = TreeIndex::build(["Data/Été.STR"]);
        let mut search = Search {
            query: "été.str".into(),
            stack: vec![(String::new(), 0, 0)],
            ..Default::default()
        };
        while search.scan(&tree, None) {}
        assert_eq!(search.hits.len(), 1);
        assert_eq!(search.hits[0].path, "data/Été.str");
        assert_eq!(search.hits[0].rank, 0);
    }

    #[test]
    fn duplicate_hits_do_not_reformat_or_downgrade_a_better_result() {
        let mut hits = Vec::new();
        Search::push(&mut hits, 2, "a.str", || "path".into());
        Search::push(&mut hits, 0, "a.str", || "exact item".into());
        for rank in [0, 2, 5] {
            Search::push(&mut hits, rank, "a.str", || panic!("rebuilt title"));
        }
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].title, "exact item");
    }
}

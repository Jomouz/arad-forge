// SPDX-License-Identifier: GPL-3.0-only
//! Passive document views and same-window tab docking.

use cpui::{IconName, Response, Ui};

use super::{
    AradForgeApp, DocumentBase, DocumentFormat, DocumentGroups, DraggedTab, GroupPlacement,
    LARGE_TABLE_BYTES, MAX_EDITOR_BYTES, ParkedDocument, PreviewState, Rendered, TabAction,
    empty_state, render_hex_bytes,
};

impl ParkedDocument {
    fn defer(&mut self, revision: u64, format: DocumentFormat) {
        *self = Self {
            path: self.path.take(),
            state: PreviewState::Deferred,
            revision,
            format,
            ..Default::default()
        };
    }
}

impl DocumentGroups {
    pub(super) fn preview(&self) -> &ParkedDocument {
        self.parked
            .path
            .as_ref()
            .and_then(|path| self.drafts.get(path))
            .unwrap_or(&self.parked)
    }

    pub(super) fn preview_mut(&mut self) -> &mut ParkedDocument {
        self.parked
            .path
            .as_ref()
            .and_then(|path| self.drafts.get_mut(path))
            .unwrap_or(&mut self.parked)
    }
}

impl AradForgeApp {
    pub(super) fn render_parked_group(&mut self, ui: &mut Ui<'_>, secondary: bool) {
        self.prepare_parked_group(ui, secondary);
        let mut action = None;
        ui.column().fill().p(8).gap(6).children(|ui| {
            let compact = ui.available_width() < 430.0 * ui.theme().text_scale.max(1.0);
            ui.flow().w_fill().items_center().gap(6).children(|ui| {
                let path = self.document_groups.parked.path.as_deref();
                if ui.key(("activate-group", path), |ui| {
                    ui.button("激活文档组")
                        .small()
                        .ghost()
                        .disabled(path.is_none())
                        .clicked()
                }) && let Some(path) = path
                {
                    action = Some(TabAction::Activate(path.to_owned()));
                }
                if !self.document_groups.is_floating()
                    && self.in_text_view()
                    && self.has_editor_text()
                    && self.document_groups.preview().state == PreviewState::Text
                    && self.document_groups.preview().active_tab == 0
                {
                    let enabled = &mut self.document_groups.sync_scroll;
                    let button = ui
                        .button("同步滚动")
                        .icon(IconName::SplitView)
                        .small()
                        .aria_label("同步滚动");
                    let button = if *enabled {
                        button.primary()
                    } else {
                        button.ghost()
                    };
                    let button = if compact { button.icon_only() } else { button };
                    if button
                        .tooltip(if *enabled {
                            "关闭同步滚动，分别浏览两个文档"
                        } else {
                            "按文档进度同步两侧纵向滚动"
                        })
                        .clicked()
                    {
                        *enabled = !*enabled;
                        ui.request_repaint();
                    }
                }
                if compact {
                    ui.line_break();
                }
                ui.row().w_fill().gap(6).items_center().children(|ui| {
                    if let Some(tab_action) = self.render_group_tabs(ui, secondary, compact) {
                        action = Some(tab_action);
                    }
                });
            });
            let palette = self.current_editor_palette(&ui.theme());
            let parked = self.document_groups.preview_mut();
            let Some(path) = &parked.path else {
                empty_state(ui, None, "未打开文件", Some("可将另一组的标签拖到这里"));
                return;
            };
            ui.row().w_fill().gap(0).items_center().children(|ui| {
                crate::ui::views::path_label(ui, path, path, false);
            });
            if parked.state == PreviewState::Pending {
                empty_state(ui, None, "正在读取文档…", None);
            } else if parked.state == PreviewState::Deferred {
                empty_state(ui, None, "大文件已暂停预览", Some("激活文档组后查看"));
            } else if parked.active_tab == 0 && parked.state == PreviewState::Text {
                parked.editor.word_wrap = self.editor.word_wrap;
                parked.editor.show_minimap = self.editor.show_minimap;
                parked.editor.show_indent_guides = self.editor.show_indent_guides;
                parked.editor.show_tab_markers = self.editor.show_tab_markers;
                if ui.key(path, |ui| parked.editor.show_preview(ui, palette)) {
                    action = Some(TabAction::Activate(path.clone()));
                }
            } else if parked.base.raw.is_empty() {
                empty_state(ui, None, "空文件", None);
            } else {
                ui.key(path, |ui| render_hex_bytes(ui, &parked.base.raw));
            }
        });
        if let Some(action) = action {
            self.apply_tab_action(ui, action);
        }
    }

    // Moving the active tab can leave the other pane with no snapshot at all.
    // Read its file directly: selecting it would change history, draft ownership,
    // the inspector, and the active string-table job.
    fn prepare_parked_group(&mut self, ui: &mut Ui<'_>, secondary: bool) {
        let group = &self.document_groups;
        if !group.parked.path.as_ref().is_some_and(|path| {
            self.session.open_tabs.contains(path) && group.contains(path) == secondary
        }) {
            let path = self
                .session
                .open_tabs
                .iter()
                .rev()
                .find(|path| group.contains(path) == secondary)
                .cloned();
            if path.is_none() && group.parked.path.is_none() {
                return;
            }
            // A split preview must reuse the same per-path view as the editor.
            // Preserve the previous preview before replacing it.
            let previous = std::mem::take(&mut self.document_groups.parked);
            if let Some(old_path) = previous.path.clone()
                && self.session.open_tabs.contains(&old_path)
                && matches!(previous.state, PreviewState::Text | PreviewState::Hex)
                && !self.document_groups.drafts.contains_key(&old_path)
            {
                self.document_groups.views.insert(old_path, previous);
            }
            self.document_groups.parked = path
                .as_ref()
                .and_then(|path| self.document_groups.views.remove(path))
                .unwrap_or_else(|| ParkedDocument {
                    path,
                    ..Default::default()
                });
        }
        let plain = self.document_format(false);
        let script = self.document_format(true);
        let revision = self.session.history.revision();
        let parked = &mut self.document_groups.parked;
        let Some(path) = &parked.path else { return };
        let format = if parked.format.script.is_some() {
            script
        } else {
            plain
        };
        if self.document_groups.drafts.contains_key(path)
            || parked.state != PreviewState::Pending
                && parked.format == format
                && parked.revision == revision
        {
            return;
        }
        let Some(source) = self.session.source_clone() else {
            return;
        };
        let source = match source.try_read() {
            Ok(source) => source,
            Err(std::sync::TryLockError::Poisoned(error)) => error.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => {
                ui.request_repaint_after(std::time::Duration::from_millis(32));
                return;
            }
        };
        // Do not synchronously read/decompile a cold large table behind the active
        // editor's background loader. A prepared, unchanged view can stay visible.
        let size = source.entry_size(path).unwrap_or_default();
        let large_table = path.ends_with(".str") && size >= LARGE_TABLE_BYTES;
        if size > MAX_EDITOR_BYTES || large_table && parked.state != PreviewState::Text {
            parked.defer(revision, plain);
            return;
        }
        let raw = source.read_file(path);
        let unchanged = parked.format == format && parked.base.raw == raw;
        if unchanged
            && parked.format.script.is_none()
            && matches!(parked.state, PreviewState::Text | PreviewState::Hex)
        {
            // Unrelated history changes cannot affect plain text or binary data.
            parked.revision = revision;
            return;
        }
        if large_table || raw.len() > MAX_EDITOR_BYTES {
            parked.defer(revision, plain);
            return;
        }
        let rendered = source.render_bytes(
            path,
            &raw,
            self.session.decompile_mode,
            self.session.auto_links,
        );
        drop(source);
        if PreviewState::for_bytes(raw.len(), Some(&rendered)) == PreviewState::Deferred {
            parked.defer(revision, script);
            return;
        }
        // Script text can change through a string-table edit despite identical bytes.
        // Keep the existing scroll, folds and layout if the resolved text is identical.
        if unchanged
            && parked.state == PreviewState::Text
            && let Rendered::Script { text, .. } = &rendered
            && parked.editor.text() == *text
        {
            parked.revision = revision;
            return;
        }
        parked.format = if matches!(rendered, Rendered::Script { .. })
            || self.session.source_is_nkpi && matches!(rendered, Rendered::Hex)
        {
            script
        } else {
            plain
        };
        parked.base = DocumentBase::new(raw, Some(&rendered));
        parked.state = match rendered {
            Rendered::Script { text, .. } | Rendered::Text { text, .. } => {
                parked.editor.set_text_keep_view(text, true);
                PreviewState::Text
            }
            _ => {
                if parked.state == PreviewState::Text {
                    parked.editor.set_text(String::new(), true);
                }
                PreviewState::Hex
            }
        };
        parked.revision = revision;
    }

    pub(super) fn handle_tab_drop(&mut self, ui: &mut Ui<'_>, secondary: bool, pane: &Response) {
        let mut target = ui.drop_target::<DraggedTab>(pane);
        let Some((x, y)) = target.pointer_relative() else {
            return;
        };
        let Some(DraggedTab(path)) = target.payload() else {
            return;
        };
        let groups = &self.document_groups;
        if groups.is_floating() || !self.session.open_tabs.contains(path) {
            return;
        }
        let (placement, hint) = if groups.secondary_tabs.is_empty() {
            if y >= 0.75 && y > x {
                (GroupPlacement::Below, "松开以在下方新建文档组")
            } else if x >= 0.75 {
                (GroupPlacement::Right, "松开以在右侧新建文档组")
            } else {
                ui.drag_preview(|ui| {
                    ui.text("拖到工作区右侧或底部以分组");
                });
                return;
            }
        } else if groups.contains(path) != secondary {
            (groups.placement, "松开以移至此文档组")
        } else {
            return;
        };
        if let Some(DraggedTab(path)) = target.drop() {
            let action = if secondary || groups.secondary_tabs.is_empty() {
                TabAction::Move(path, placement)
            } else {
                TabAction::Dock(path)
            };
            self.apply_tab_action(ui, action);
        } else {
            ui.drag_preview(|ui| {
                ui.text(hint);
            });
        }
    }
}

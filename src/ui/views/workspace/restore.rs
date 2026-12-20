// SPDX-License-Identifier: GPL-3.0-only
//! Restore navigation only, never text/dirty buffers or pending operations.
use super::{AradForgeApp, DocumentGroups, GroupPlacement, MAX_EDITOR_BYTES};
use crate::core::script::buffer::Pos;
use crate::service::prefs::{MAX_RECENT, MAX_WORKSPACE_TABS, WorkspaceBookmark};

impl DocumentGroups {
    pub(crate) fn is_split(&self) -> bool {
        !self.secondary_tabs.is_empty() && !self.is_floating()
    }
}

impl AradForgeApp {
    pub(crate) fn remember_workspace(&mut self) {
        let Some(path) = self.session.source_path() else {
            return;
        };
        let Some(source) = path.to_str() else { return };
        self.prefs.workspaces.retain(|w| w.source != source);
        if !self.prefs.restore_tabs || !self.prefs.recent_archives.iter().any(|r| r == source) {
            return;
        }
        let mut tabs = self
            .session
            .open_tabs
            .iter()
            .filter(|p| WorkspaceBookmark::valid_path(p))
            .take(MAX_WORKSPACE_TABS)
            .cloned()
            .collect::<Vec<_>>();
        let Some(active) = self
            .session
            .selected_path
            .as_ref()
            .filter(|p| WorkspaceBookmark::valid_path(p))
            .or_else(|| tabs.first())
            .cloned()
        else {
            return;
        };
        if !tabs.contains(&active) {
            tabs.truncate(MAX_WORKSPACE_TABS - 1);
            tabs.push(active.clone());
        }
        let group = &self.document_groups;
        let second = tabs.iter().filter(|p| group.contains(p)).cloned().collect();
        let below = if group.is_floating() {
            group.docked_placement
        } else {
            group.placement
        } == GroupPlacement::Below;
        let caret = if self.session.selected_path.as_ref() == Some(&active) {
            group
                .restored_caret
                .filter(|(id, _)| *id == self.session.media_revision)
                .map_or_else(|| self.editor.caret(), |(_, pos)| pos)
        } else {
            Pos::default()
        };
        self.prefs.workspaces.insert(
            0,
            WorkspaceBookmark {
                source: source.to_owned(),
                tabs,
                second,
                active,
                below,
                split: if below {
                    group.split_height
                } else {
                    group.split_width
                },
                line: caret.line,
                col: caret.col,
                inspector: self.right_tab,
            },
        );
        self.prefs.workspaces.truncate(MAX_RECENT);
    }

    pub(crate) fn restore_workspace(&mut self) {
        if !self.prefs.restore_tabs
            || self.prefs.workspaces.is_empty()
            || !self.session.open_tabs.is_empty()
            || self.has_unapplied_edits()
        {
            return;
        }
        let Some(source) = self.session.source_clone() else {
            return;
        };
        let source = source.read().unwrap_or_else(|e| e.into_inner());
        let Some(path) = source.source_path().and_then(|p| p.to_str()) else {
            return;
        };
        let Some(w) = self.prefs.workspaces.iter().find(|w| w.source == path) else {
            return;
        };
        if !self.prefs.recent_archives.contains(&w.source) {
            return;
        }
        // A reopened archive can have different entries and sizes. Restore the
        // tabs, but never read an oversized entry just to recover navigation.
        let mut tabs = Vec::new();
        let mut active = None;
        for path in w.tabs.iter().take(MAX_WORKSPACE_TABS) {
            if !WorkspaceBookmark::valid_path(path) || tabs.contains(path) {
                continue;
            }
            let Some(size) = source.entry_size(path) else {
                continue;
            };
            if size <= MAX_EDITOR_BYTES && (active.is_none() || path == &w.active) {
                active = Some(path.clone());
            }
            tabs.push(path.clone());
        }
        drop(source);
        if tabs.is_empty() {
            return;
        }
        let group = &mut self.document_groups;
        group.secondary_tabs = tabs
            .iter()
            .filter(|p| w.second.contains(p))
            .cloned()
            .collect();
        if group.secondary_tabs.len() == tabs.len() {
            group.secondary_tabs.clear();
        }
        group.placement = if w.below {
            group.split_height = w.split;
            GroupPlacement::Below
        } else {
            group.split_width = w.split;
            GroupPlacement::Right
        };
        group.docked_placement = group.placement;
        self.session.open_tabs = tabs;
        self.right_tab = w.inspector.min(3);
        let Some(active) = active else { return };
        group.secondary_active = group.contains(&active);
        let caret = (active == w.active).then_some(Pos::new(w.line, w.col));
        self.select_file(&active);
        self.document_groups.restored_caret = caret.map(|pos| (self.session.media_revision, pos));
        self.apply_restored_caret();
    }

    pub(super) fn apply_restored_caret(&mut self) {
        // For a background string table the placeholder cannot clamp the byte
        // column yet. Any explicit navigation cancels this restoration instead.
        if !self.session.loading_string_table()
            && let Some((revision, pos)) = self.document_groups.restored_caret.take()
            && revision == self.session.media_revision
            && !self.editor.is_dirty()
        {
            self.editor.select_range(pos, pos);
        }
    }
}

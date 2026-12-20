// SPDX-License-Identifier: GPL-3.0-only
//! Global application commands and CPUI keyboard bindings.

use cpui::Keymap;

use super::widgets::EditorCmd;

cpui::actions! {
    pub enum Command {
        QuickOpen = "quick-open",
        Palette = "command-palette",
        SaveCopy = "save-copy",
        OpenArchive = "open-archive",
        ApplyEdit = "apply-edit",
        ToggleTheme = "toggle-theme",
        Find = "editor-find",
        Replace = "editor-replace",
        GotoLine = "editor-goto-line",
        GotoSymbol = "editor-goto-symbol",
        EditTagBookmark = "editor-edit-tag-bookmark",
        ToggleComment = "editor-toggle-comment",
        DuplicateLine = "editor-duplicate-line",
        DeleteLine = "editor-delete-line",
        MoveLineUp = "editor-move-line-up",
        MoveLineDown = "editor-move-line-down",
        FoldAtCaret = "editor-fold-at-caret",
        UnfoldAtCaret = "editor-unfold-at-caret",
        FoldAll = "editor-fold-all",
        UnfoldAll = "editor-unfold-all",
        Complete = "editor-complete",
        FormatDocument = "editor-format-document",
        ZoomIn = "editor-zoom-in",
        ZoomOut = "editor-zoom-out",
        ZoomReset = "editor-zoom-reset",
        NavBack = "nav-back",
        NavForward = "nav-forward",
        ToggleLeftPane = "toggle-left-pane",
        ToggleRightPane = "toggle-right-pane",
        CloseTab = "close-tab",
        OpenAnnotations = "open-annotations",
        RenameSelected = "rename-selected",
    }
}

pub const KEYMAP_BINDINGS: &[(&str, Command)] = &[
    ("ctrl-p", Command::QuickOpen),
    ("ctrl-shift-p", Command::Palette),
    ("ctrl-shift-s", Command::SaveCopy),
    ("ctrl-o", Command::OpenArchive),
    ("ctrl-s", Command::ApplyEdit),
    ("ctrl-t", Command::ToggleTheme),
    ("ctrl-f", Command::Find),
    ("ctrl-h", Command::Replace),
    ("ctrl-g", Command::GotoLine),
    ("ctrl-shift-o", Command::GotoSymbol),
    ("alt-b", Command::EditTagBookmark),
    ("ctrl-/", Command::ToggleComment),
    ("ctrl-d", Command::DuplicateLine),
    ("ctrl-shift-k", Command::DeleteLine),
    ("alt-up", Command::MoveLineUp),
    ("alt-down", Command::MoveLineDown),
    ("ctrl-shift-[", Command::FoldAtCaret),
    ("ctrl-shift-]", Command::UnfoldAtCaret),
    ("ctrl-alt-[", Command::FoldAll),
    ("ctrl-alt-]", Command::UnfoldAll),
    ("ctrl-space", Command::Complete),
    ("shift-alt-f", Command::FormatDocument),
    ("ctrl-=", Command::ZoomIn),
    ("ctrl--", Command::ZoomOut),
    ("ctrl-0", Command::ZoomReset),
    ("alt-left", Command::NavBack),
    ("alt-right", Command::NavForward),
    ("ctrl-b", Command::ToggleLeftPane),
    ("ctrl-alt-b", Command::ToggleRightPane),
    ("ctrl-w", Command::CloseTab),
    ("ctrl-,", Command::OpenAnnotations),
    ("f2", Command::RenameSelected),
];

pub fn default_keymap() -> Keymap {
    let mut km = Keymap::new();
    for &(spec, cmd) in KEYMAP_BINDINGS {
        km = km.bind(spec, cmd);
    }
    km
}

impl Command {
    /// Maps a global workbench shortcut command to the corresponding `CodeEditor` command, if any.
    pub fn to_editor_cmd(self) -> Option<EditorCmd> {
        match self {
            Self::Find => Some(EditorCmd::Find),
            Self::Replace => Some(EditorCmd::Replace),
            Self::GotoLine => Some(EditorCmd::GotoLine),
            Self::GotoSymbol => Some(EditorCmd::GotoSymbol),
            Self::EditTagBookmark => Some(EditorCmd::EditTagBookmark),
            Self::ToggleComment => Some(EditorCmd::ToggleComment),
            Self::DuplicateLine => Some(EditorCmd::DuplicateLine),
            Self::DeleteLine => Some(EditorCmd::DeleteLine),
            Self::MoveLineUp => Some(EditorCmd::MoveLineUp),
            Self::MoveLineDown => Some(EditorCmd::MoveLineDown),
            Self::FoldAtCaret => Some(EditorCmd::FoldAtCaret),
            Self::UnfoldAtCaret => Some(EditorCmd::UnfoldAtCaret),
            Self::FoldAll => Some(EditorCmd::FoldAll),
            Self::UnfoldAll => Some(EditorCmd::UnfoldAll),
            Self::Complete => Some(EditorCmd::Complete),
            Self::ZoomIn => Some(EditorCmd::ZoomIn),
            Self::ZoomOut => Some(EditorCmd::ZoomOut),
            Self::ZoomReset => Some(EditorCmd::ZoomReset),
            _ => None,
        }
    }
}

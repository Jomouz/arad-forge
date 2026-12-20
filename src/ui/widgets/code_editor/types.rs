// SPDX-License-Identifier: GPL-3.0-only
//! Public data types for the canvas IDE code editor.

use std::ops::Range;

use cpui::Rect;

use crate::core::script::{buffer::Pos, lst::LstEntry, paths::ArchiveLink, structure::Section};
use crate::core::text::search::SearchOptions;
use crate::ui::theme::EditorPalette;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiagnosticSeverity {
    Error,
    Warning,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LineDiagnostic {
    pub line: usize,
    pub severity: DiagnosticSeverity,
    pub message: String,
    pub highlight_row: bool,
    pub inline_badge: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EditorCmd {
    Find,
    Replace,
    GotoLine,
    GotoSymbol,
    EditTagBookmark,
    ToggleComment,
    DuplicateLine,
    DeleteLine,
    MoveLineUp,
    MoveLineDown,
    FoldAtCaret,
    UnfoldAtCaret,
    FoldAll,
    UnfoldAll,
    Complete,
    ZoomIn,
    ZoomOut,
    ZoomReset,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HoverTarget {
    SoundRef {
        raw: String,
        line: usize,
        range: Range<usize>,
    },
    Tag {
        raw: String,
        norm: String,
        line: usize,
        range: Range<usize>,
    },
    Link {
        id: i32,
        name: String,
    },
    Path {
        raw: String,
        line: usize,
        range: Range<usize>,
        lst_id: Option<i32>,
    },
    /// Visual asset or typed game-data operand shown in a floating overlay.
    MediaRef {
        raw: String,
        frames: MediaHoverFrames,
        line: usize,
        range: Range<usize>,
    },
    Diagnostic {
        msg: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MediaHoverFrames {
    Adjacent(Option<usize>),
    UiControl(Vec<usize>),
    Records(std::sync::Arc<crate::core::game_data::Reference>),
}

/// Active mouse-near media preview request emitted by `CodeEditor` for rendering in a CPUI overlay.
#[derive(Clone, Debug, PartialEq)]
pub struct MediaHoverRequest {
    pub raw_path: String,
    pub frames: MediaHoverFrames,
    /// Window-space anchor rectangle near the pointer / hovered path token.
    pub anchor: Rect,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CardStyle {
    Normal,
    Muted,
    Accent,
    Warn,
}

#[derive(Clone, Debug)]
pub struct HoverCard {
    pub title: String,
    pub lines: Vec<(String, CardStyle)>,
    /// If present, enables quick `"编辑书签"` and `"复制注释"` buttons right on the hover card.
    pub tag_norm: Option<String>,
    /// Full comment text copied when clicking `"复制注释"`.
    pub copy_text: Option<String>,
    /// True if F12 can jump to a paired open/close tag.
    pub can_jump_pair: bool,
    /// The archive file or directory followed from the hover card.
    pub archive_link: Option<ArchiveLink>,
}

pub type HoverProvider<'a> = dyn Fn(&HoverTarget, &[String], &[Section]) -> Option<HoverCard> + 'a;
pub type CompletionProvider<'a> = dyn Fn(&str, &[Section]) -> Vec<(String, String)> + 'a;
pub type SummaryProvider<'a> = dyn Fn(&Section, &[String]) -> Option<String> + 'a;

pub struct EditorCtx<'a> {
    pub palette: EditorPalette,
    pub hover: &'a HoverProvider<'a>,
    /// Short bookmark hint for this occurrence and the current unsaved editor buffer.
    pub tag_summary: &'a SummaryProvider<'a>,
    pub completions: &'a CompletionProvider<'a>,
    /// Resolve raw path text. The second argument marks a parsed LST registration.
    pub resolve_path: &'a dyn Fn(&str, bool) -> Option<ArchiveLink>,
    /// Parsed entries for exactly the editor revision provided by the host.
    pub lst_entries: Option<(u64, &'a [LstEntry])>,
    pub status_note: Option<&'a str>,
}

impl<'a> EditorCtx<'a> {
    pub(super) fn current_lst_entries(&self, revision: u64) -> &'a [LstEntry] {
        match self.lst_entries {
            Some((version, entries)) if version == revision => entries,
            _ => &[],
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct EditorOutput {
    pub play_sound: Option<String>,
    pub changed: bool,
    pub archive_link: Option<ArchiveLink>,
    pub open_reference: Option<crate::core::game_data::Reference>,
    pub locate_file: bool,
    pub edit_tag_bookmark: Option<String>,
    pub copy_bookmark_toast: Option<String>,
    pub format_requested: bool,
    pub check_requested: bool,
    pub inlay_toggled: bool,
    pub hover_changed: bool,
    /// Visual operand and its window-space anchor.
    pub media_hover: Option<MediaHoverRequest>,
}

#[derive(Clone, Debug, Default)]
pub struct FindState {
    pub open: bool,
    pub replace_mode: bool,
    pub focus_query: bool,
    pub query: String,
    pub replacement: String,
    pub opts: SearchOptions,
    pub matches: Vec<(usize, Range<usize>)>,
    pub current: usize,
    pub error: Option<String>,
    pub(super) truncated: bool,
    pub(super) last_key: Option<(u64, String, SearchOptions)>,
    pub(super) select_first: bool,
    pub(super) section: Option<SectionFind>,
}

#[derive(Clone, Debug)]
pub(super) struct SectionFind {
    pub name: String,
    pub tag_line: usize,
    pub start: Pos,
    pub end: Pos,
    pub version: u64,
    pub close_line: Option<usize>,
}

impl FindState {
    pub(super) fn matches_in_row(&self, line: usize, start: usize, end: usize) -> Range<usize> {
        let first = self
            .matches
            .partition_point(|(l, range)| (*l, range.end) <= (line, start));
        let count =
            self.matches[first..].partition_point(|(l, range)| (*l, range.start) < (line, end));
        first..first + count
    }
}

#[derive(Clone, Debug)]
pub struct CompletionState {
    pub line: usize,
    pub start_col: usize,
    pub items: Vec<(String, String)>,
    pub selected: usize,
    pub scroll: usize,
}

#[derive(Clone, Debug, Default)]
pub struct SymbolPickerState {
    pub open: bool,
    pub focus: bool,
    pub query: String,
    pub selected: usize,
    pub(super) version: Option<u64>,
    pub(super) entries: Vec<SymbolEntry>,
    pub(super) rows: Vec<SymbolRow>,
}

#[derive(Clone, Debug, Default)]
pub(super) struct SymbolEntry {
    pub parent: Option<usize>,
    pub note: Option<String>,
}

#[derive(Clone, Debug)]
pub(super) struct SymbolRow {
    pub index: usize,
    pub context: String,
    pub note: String,
}

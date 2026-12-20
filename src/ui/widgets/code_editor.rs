// SPDX-License-Identifier: GPL-3.0-only
//! Custom IDE-grade PVF code editor built on CPUI `canvas`.

mod commands;
mod hover;
mod input;
mod layout;
mod overlays;
mod paint;
mod sections;
pub mod types;

use std::collections::{BTreeSet, HashMap};
use std::ops::Range;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use cpui::{Font, IconName, Rect, Style, Ui};

use crate::core::catalog::normalize_tag;
use crate::core::script::buffer::{Pos, Selection, TextBuffer, UndoStack};
use crate::core::script::structure::{DocStructure, Section};
use crate::core::script::syntax::{Token, TokenKind, tokenize_line};
use crate::service::mcp::EditorCursorSnapshot;
use crate::service::session::PreparedText;

pub(crate) use hover::CROSSING_MS;
use hover::HoverState;
use paint::HoverCardHitbox;
pub(crate) use sections::SectionAction;
pub use types::{
    CardStyle, CompletionState, DiagnosticSeverity, EditorCmd, EditorCtx, EditorOutput, FindState,
    HoverCard, HoverTarget, LineDiagnostic, MediaHoverFrames, MediaHoverRequest, SymbolPickerState,
};

pub(crate) fn hover_menu(ui: &mut Ui<'_>, enabled: &mut bool, ctrl: &mut bool) -> bool {
    let mut changed = false;
    ui.submenu("悬浮注释")
        .icon(IconName::MessageSquare)
        .children(|ui| {
            for (label, on, held) in [
                ("常开", true, false),
                ("按住 Ctrl 显示", true, true),
                ("关闭", false, false),
            ] {
                if ui
                    .menu_item(label)
                    .checked(*enabled == on && (!on || *ctrl == held))
                    .clicked()
                {
                    *enabled = on;
                    *ctrl = held;
                    changed = true;
                }
            }
        });
    changed
}

pub(super) const DEFAULT_FONT_SIZE: f32 = 14.0;
const MIN_FONT_SIZE: u8 = 10;
const MAX_FONT_SIZE: u8 = 22;
pub(super) const TAB_STOPS: usize = 4;
pub(super) const MINIMAP_WIDTH: f32 = 84.0;
const COMPLETION_ROW_H: f32 = 22.0;
static EDITOR_REVISIONS: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Copy, Debug)]
pub(super) struct EditorMetrics {
    pub font: Font,
    pub line_h: f32,
    pub cell: f32,
    pub gutter_w: f32,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SelectionOrigin {
    Editor,
    Find,
    ClearedFind,
}

#[derive(Clone, Copy)]
enum PointerSelection {
    Text { start: (f32, f32), moved: bool },
    Lines { anchor: usize },
    Block(BlockDrag),
}

#[derive(Clone, Copy)]
struct BlockDrag {
    anchor: (usize, f32),
    end: (usize, f32),
}

impl BlockDrag {
    fn rows(self) -> Range<usize> {
        self.anchor.0.min(self.end.0)..self.anchor.0.max(self.end.0) + 1
    }

    fn edges(self) -> (f32, f32) {
        (self.anchor.1.min(self.end.1), self.anchor.1.max(self.end.1))
    }
}

pub struct CodeEditor {
    pub(crate) record_kinds: &'static [crate::core::game_data::ReferenceKind],
    pub(super) sound_refs: Vec<crate::core::script::sound::SoundReference>,
    pub(super) buf: TextBuffer,
    pub(super) sel: Selection,
    selection_origin: SelectionOrigin,
    block_selection: Vec<(usize, Range<usize>)>,
    block_active_row: usize,
    selection_char_count: Option<usize>,
    caret_word: Option<(u64, Pos, Range<usize>)>,
    pub(super) undo: UndoStack,
    pub(super) read_only: bool,
    pub(super) version: u64,

    pub(super) states: Vec<bool>,
    pub(super) structure: DocStructure,
    pub(super) fold_map: HashMap<usize, usize>,

    pub(super) folded: BTreeSet<usize>,
    pub(super) visible: Vec<usize>,

    pub(super) font_size: f32,
    pub show_inlay_bookmarks: bool,
    pub show_minimap: bool,
    pub show_indent_guides: bool,
    pub show_tab_markers: bool,
    pub word_wrap: bool,
    visual_rows: Vec<layout::VisualRow>,
    content_width: f32,
    layout_key: Option<(u64, u32, u32, u32, bool)>,
    pub show_hover_cards: bool,
    pub hover_requires_ctrl: bool,
    hover_ctrl_down: bool,
    pub show_media_hover: bool,
    pub(super) scroll_y: f32,
    max_scroll_y: f32,
    pub(super) scroll_x: f32,
    pub(super) desired_x: Option<f32>,
    width_context: Option<(u64, u32)>,
    pub(super) width_cache: HashMap<char, f32>,
    pub(super) token_cache: HashMap<usize, (u64, Arc<[Token]>)>,
    dungeon_layouts: std::cell::OnceCell<Vec<crate::core::script::dungeon::Layout>>,
    ui_control_images: Option<(usize, Vec<crate::core::script::ui_controls::ImageRef>)>,
    pub(super) minimap_cache: (u64, usize, Vec<(usize, usize, TokenKind)>),

    pointer_selection: Option<PointerSelection>,
    pub(super) minimap_drag: bool,
    pub(super) reveal_caret: bool,
    pub(super) last_rect: Rect,

    pub find: FindState,
    section_menu_target: Option<(u64, usize)>,
    hover: HoverState,
    pub(super) hover_forced: Option<(HoverTarget, (f32, f32))>,
    hover_hitbox: Option<HoverCardHitbox>,
    completion_rect: Option<Rect>,
    popup_press: Option<input::PopupAction>,
    pub completion: Option<CompletionState>,
    pub symbols: SymbolPickerState,
    pub(super) goto_open: bool,
    goto_focus: bool,
    goto_text: String,

    diagnostics: Vec<(usize, String)>,
    lint_diagnostics: Vec<LineDiagnostic>,
    diagnostic_index: Arc<DiagnosticIndex>,
    canvas_focused: bool,
    focus_canvas: bool,
    pending: Vec<EditorCmd>,
}

#[derive(Clone, Debug)]
pub(super) struct LineDiagEntry {
    pub severity: DiagnosticSeverity,
    pub message: String,
    pub highlight_row: bool,
    pub inline_badge: Option<String>,
}

#[derive(Default)]
struct DiagnosticIndex {
    by_line: HashMap<usize, LineDiagEntry>,
    lines: Vec<(usize, DiagnosticSeverity)>,
}

/// At a caret boundary both adjacent tokens are candidates, in source order.
fn tokens_at(tokens: &[Token], col: usize) -> impl Iterator<Item = &Token> {
    let first = tokens.partition_point(|tok| tok.range.end < col);
    tokens[first..]
        .iter()
        .take_while(move |tok| tok.range.start <= col)
}

impl Default for CodeEditor {
    fn default() -> Self {
        Self::new()
    }
}

impl CodeEditor {
    pub fn new() -> Self {
        let mut ed = Self {
            focus_canvas: false,
            record_kinds: &[],
            sound_refs: Vec::new(),
            buf: TextBuffer::default(),
            sel: Selection::default(),
            selection_origin: SelectionOrigin::Editor,
            block_selection: Vec::new(),
            block_active_row: 0,
            selection_char_count: None,
            caret_word: None,
            undo: UndoStack::new(),
            read_only: true,
            version: 0,
            states: vec![false],
            structure: DocStructure::default(),
            fold_map: HashMap::new(),
            folded: BTreeSet::new(),
            visible: vec![0],
            font_size: DEFAULT_FONT_SIZE,
            show_inlay_bookmarks: true,
            show_minimap: true,
            show_indent_guides: true,
            show_tab_markers: true,
            word_wrap: true,
            visual_rows: Vec::new(),
            content_width: 0.0,
            layout_key: None,
            show_hover_cards: true,
            hover_requires_ctrl: false,
            hover_ctrl_down: false,
            show_media_hover: true,
            scroll_y: 0.0,
            max_scroll_y: 0.0,
            scroll_x: 0.0,
            desired_x: None,
            width_context: None,
            width_cache: HashMap::new(),
            token_cache: HashMap::new(),
            dungeon_layouts: Default::default(),
            ui_control_images: None,
            minimap_cache: (u64::MAX, 0, Vec::new()),
            pointer_selection: None,
            minimap_drag: false,
            reveal_caret: false,
            last_rect: Rect::new(0.0, 0.0, 600.0, 400.0),
            find: FindState::default(),
            section_menu_target: None,
            hover: HoverState::default(),
            hover_forced: None,
            hover_hitbox: None,
            completion_rect: None,
            popup_press: None,
            completion: None,
            symbols: SymbolPickerState::default(),
            goto_open: false,
            goto_focus: false,
            goto_text: String::new(),
            diagnostics: Vec::new(),
            lint_diagnostics: Vec::new(),
            diagnostic_index: Arc::default(),
            canvas_focused: false,
            pending: Vec::new(),
        };
        ed.set_text(String::new(), true);
        ed
    }

    pub fn set_text(&mut self, text: String, read_only: bool) {
        self.set_prepared_text(PreparedText::new(&text), read_only);
    }

    pub(crate) fn set_prepared_text(&mut self, text: PreparedText, read_only: bool) {
        if self.find.section.is_some() {
            self.close_find();
        }
        self.visual_rows.clear();
        self.layout_key = None;
        self.buf = text.buffer;
        self.states = text.states;
        self.sound_refs = text.sound_refs;
        self.structure = text.structure;
        self.set_selection(Selection::collapsed(Pos::default()));
        self.undo.clear();
        self.read_only = read_only;
        self.advance_revision();
        self.folded.clear();
        self.scroll_y = 0.0;
        self.max_scroll_y = 0.0;
        self.scroll_x = 0.0;
        self.desired_x = None;
        self.reveal_caret = false;
        self.deactivate_view();
        self.goto_open = false;
        self.symbols.open = false;
        self.diagnostics.clear();
        self.lint_diagnostics.clear();
        self.token_cache.clear();
        self.rebuild_folds();
    }

    pub(crate) fn set_read_only(&mut self, read_only: bool) {
        self.read_only = read_only;
    }

    pub fn is_read_only(&self) -> bool {
        self.read_only
    }

    /// Focus of the editor canvas on its most recent frame, excluding its input bars.
    pub fn has_focus(&self) -> bool {
        self.canvas_focused
    }

    pub(crate) fn deactivate_view(&mut self) {
        self.canvas_focused = false;
        self.focus_canvas = false;
        self.pointer_selection = None;
        self.minimap_drag = false;
        self.dismiss_hover(None);
        self.completion_rect = None;
        self.popup_press = None;
        self.completion = None;
        self.pending.clear();
        self.goto_focus = false;
        self.symbols.focus = false;
        self.find.focus_query = false;
    }

    // The keymap also reports shortcuts not claimed by a focused text input.
    // Keep explicit requests to open the editor's search and navigation bars.
    pub(crate) fn suppress_canvas_commands(&mut self) {
        self.pending.retain(|cmd| {
            matches!(
                cmd,
                EditorCmd::Find | EditorCmd::Replace | EditorCmd::GotoLine | EditorCmd::GotoSymbol
            )
        });
    }

    pub(crate) fn prime_view_width(&mut self, container_width: f32) {
        let minimap = if self.show_minimap {
            MINIMAP_WIDTH
        } else {
            0.0
        };
        // The canvas sits inside an editor row with a one-pixel border.
        self.last_rect.w = (container_width - minimap - 2.0).max(80.0);
    }

    pub fn set_text_keep_view(&mut self, text: String, read_only: bool) {
        self.set_prepared_text_keep_view(PreparedText::new(&text), read_only);
    }

    pub(crate) fn set_prepared_text_keep_view(&mut self, text: PreparedText, read_only: bool) {
        // Applying an edit reloads the same file. Keep both sides of the save
        // point only when the reloaded text (including line endings) is exact.
        if !self.is_dirty()
            && (self.undo.can_undo() || self.undo.can_redo())
            && self.buf == text.buffer
        {
            self.deactivate_view();
            self.read_only = read_only;
            self.set_diagnostics(Vec::new());
            return;
        }
        let prev_caret = self.sel.caret;
        let prev_sy = self.scroll_y;
        let prev_sx = self.scroll_x;
        let prev_folded = self.folded.clone();
        self.set_prepared_text(text, read_only);
        self.set_selection(Selection::collapsed(self.buf.clamp(prev_caret)));
        self.scroll_y = prev_sy;
        self.scroll_x = prev_sx;
        for f in prev_folded {
            if self.fold_map.contains_key(&f) {
                self.folded.insert(f);
            }
        }
        if !self.folded.is_empty() {
            self.rebuild_visible();
        }
    }

    pub fn text(&self) -> String {
        self.buf.to_text()
    }

    pub fn is_dirty(&self) -> bool {
        self.undo.is_dirty()
    }

    pub(crate) fn edit_version(&self) -> u64 {
        self.version
    }

    fn advance_revision(&mut self) {
        // A reopened tab can contain a new draft even at the same path.
        self.version = EDITOR_REVISIONS.fetch_add(1, Ordering::Relaxed);
    }

    pub fn mark_saved(&mut self) {
        self.undo.mark_saved();
    }

    pub(crate) fn restore_draft_text(&mut self, text: String) {
        self.set_text(text, false);
        self.undo.mark_recovered_draft();
        self.advance_revision();
    }

    pub fn caret(&self) -> Pos {
        self.sel.caret
    }

    pub fn font_size(&self) -> f32 {
        self.font_size
    }

    pub fn lines(&self) -> &[String] {
        self.buf.lines()
    }

    pub fn states(&self) -> &[bool] {
        &self.states
    }

    pub(crate) fn dungeon_layouts(&self) -> &[crate::core::script::dungeon::Layout] {
        self.dungeon_layouts
            .get_or_init(|| crate::core::script::dungeon::layouts(self.lines(), self.outline()))
    }

    pub fn outline(&self) -> &[Section] {
        &self.structure.sections
    }

    pub fn breadcrumb_indices(&self) -> Vec<usize> {
        self.structure.breadcrumb(self.sel.caret.line)
    }

    /// Captures the live 1-based cursor line, active innermost `[section]`,
    /// and optional selected text snippet (capped at 1,200 chars) for AI MCP context.
    pub fn cursor_snapshot(&self) -> EditorCursorSnapshot {
        let line_1based = self.sel.caret.line + 1;
        let active_section = self
            .structure
            .breadcrumb(self.sel.caret.line)
            .last()
            .and_then(|&idx| self.structure.sections.get(idx))
            .map(|sec| format!("[{}]", sec.name));

        let (selected_lines, selected_text) = if self.has_selection() {
            let mut it = self.selected_parts(Some("\n")).flat_map(str::chars);
            let capped: String = it.by_ref().take(1200).collect();
            let text = if it.next().is_some() {
                format!("{capped}\n...(已截断)")
            } else {
                capped
            };
            let (first, last) = if let (Some((first, _)), Some((last, _))) =
                (self.block_selection.first(), self.block_selection.last())
            {
                (*first, *last)
            } else {
                let (s, e) = self.sel.range();
                (s.line, e.line)
            };
            (Some((first + 1, last + 1)), Some(text))
        } else {
            (None, None)
        };

        EditorCursorSnapshot {
            line_1based,
            active_section,
            selected_lines,
            selected_text,
        }
    }

    pub fn goto_line(&mut self, line0: usize) {
        let line = line0.min(self.buf.line_count().saturating_sub(1));
        self.unfold_containing(line);
        self.set_selection(Selection::collapsed(Pos::new(line, 0)));
        self.desired_x = None;
        self.reveal_caret = true;
    }

    pub fn select_range(&mut self, start: Pos, end: Pos) {
        let s = self.buf.clamp(start);
        let e = self.buf.clamp(end);
        self.unfold_containing(s.line);
        self.unfold_containing(e.line);
        self.set_selection(Selection::new(s, e));
        self.desired_x = None;
        self.reveal_caret = true;
    }

    fn set_selection(&mut self, selection: Selection) {
        if self.sel != selection || !self.block_selection.is_empty() {
            self.selection_char_count = None;
        }
        self.block_selection.clear();
        self.selection_origin = SelectionOrigin::Editor;
        self.sel = selection;
    }

    fn has_selection(&self) -> bool {
        !self.sel.is_empty() || !self.block_selection.is_empty()
    }

    fn selected_parts(&self, line_ending: Option<&'static str>) -> impl Iterator<Item = &str> {
        let (start, end) = self.sel.range();
        let linear = self
            .block_selection
            .is_empty()
            .then(|| self.buf.slice_parts(start, end, line_ending));
        linear
            .into_iter()
            .flatten()
            .chain(
                self.block_selection
                    .iter()
                    .enumerate()
                    .flat_map(move |(i, (line, range))| {
                        [
                            if i == 0 { "" } else { "\n" },
                            &self.buf.line(*line)[range.clone()],
                        ]
                    }),
            )
    }

    fn selected_text(&self) -> Option<String> {
        self.has_selection()
            .then(|| self.selected_parts(None).collect())
    }

    fn block_drag(&self) -> Option<BlockDrag> {
        match self.pointer_selection {
            Some(PointerSelection::Block(drag)) if drag.anchor.1 != drag.end.1 => Some(drag),
            _ => None,
        }
    }

    pub fn highlight_query(&mut self, query: &str) {
        if query.is_empty() {
            return;
        }
        self.close_find();
        self.find.query = query.to_owned();
        self.find.opts = Default::default();
        self.find.replace_mode = false;
        self.find.open = true;
        self.find.select_first = true;
    }

    pub fn set_diagnostics(&mut self, diags: Vec<(usize, String)>) {
        self.diagnostics = diags;
        self.index_diagnostics();
    }

    /// Sets live lint/audit diagnostics (such as `.lst` missing targets and duplicate registrations)
    /// without clearing compile or syntax error diagnostics.
    pub fn set_lint_diagnostics(&mut self, diags: Vec<LineDiagnostic>) {
        if self.lint_diagnostics == diags {
            return;
        }
        self.lint_diagnostics = diags;
        self.index_diagnostics();
    }

    pub fn push_cmd(&mut self, cmd: EditorCmd) {
        self.pending.push(cmd);
    }

    /// Returns the normalized tag name directly under the caret, or the innermost enclosing section tag.
    pub fn active_tag_norm(&mut self) -> Option<String> {
        let pos = self.sel.caret;
        let toks = self.line_tokens(pos.line);
        let line_str = self.buf.line(pos.line);
        for tok in tokens_at(&toks, pos.col) {
            if matches!(tok.kind, TokenKind::Tag | TokenKind::CloseTag) {
                let norm = normalize_tag(&line_str[tok.range.clone()]);
                if !norm.is_empty() {
                    return Some(norm);
                }
            }
        }
        self.structure
            .breadcrumb(pos.line)
            .last()
            .map(|&i| self.structure.sections[i].norm.clone())
    }

    /// Test / snapshot helper to force display of a hover bookmark card at canvas position `pos`.
    pub fn force_hover_for_preview(&mut self, target: HoverTarget, pos: (f32, f32)) {
        self.hover_forced = Some((target, pos));
    }

    /// Test / snapshot helper to force open the tag completion popup.
    pub fn force_completion_for_preview(&mut self, items: Vec<(String, String)>) {
        self.completion = Some(CompletionState {
            line: self.sel.caret.line,
            start_col: self.sel.caret.col,
            items,
            selected: 0,
            scroll: 0,
        });
    }

    pub(super) fn line_tokens(&mut self, line: usize) -> Arc<[Token]> {
        if let Some((ver, toks)) = self.token_cache.get(&line)
            && *ver == self.version
        {
            return toks.clone();
        }
        let in_str = self.states.get(line).copied().unwrap_or(false);
        let (toks, _) = tokenize_line(self.buf.line(line), in_str);
        let toks: Arc<[Token]> = toks.into();
        self.token_cache.insert(line, (self.version, toks.clone()));
        toks
    }

    pub(super) fn x_of(&mut self, ui: &Ui<'_>, m: EditorMetrics, line: usize, col: usize) -> f32 {
        let s = self.buf.line(line);
        let col = col.min(s.len());
        let mut x = 0.0f32;
        let tab_px = m.cell * (TAB_STOPS as f32);
        for (idx, ch) in s.char_indices() {
            if idx >= col {
                break;
            }
            if ch == '\t' {
                x = ((x / tab_px).floor() + 1.0) * tab_px;
            } else {
                x += measure_char(&mut self.width_cache, ui, m, ch);
            }
        }
        x
    }

    pub(super) fn reveal_caret_in_view(
        &mut self,
        ui: &Ui<'_>,
        m: EditorMetrics,
        view_w: f32,
        view_h: f32,
    ) {
        if let Some(vi) = self.visual_row_index(self.sel.caret) {
            let cy = (vi as f32) * m.line_h;
            if cy < self.scroll_y {
                self.scroll_y = cy;
            } else if cy + m.line_h > self.scroll_y + view_h {
                self.scroll_y = (cy + m.line_h - view_h).max(0.0);
            }
        }
        if self.word_wrap {
            self.scroll_x = 0.0;
            return;
        }
        let cx = self.x_of(ui, m, self.sel.caret.line, self.sel.caret.col);
        let text_w = (view_w - m.gutter_w - 16.0).max(60.0);
        if cx < self.scroll_x {
            self.scroll_x = cx;
        } else if cx > self.scroll_x + text_w {
            self.scroll_x = cx - text_w;
        }
    }

    // Rebuild only on edits/checks, not on every paint or caret blink. Keep the
    // first message per line for hover, but count every diagnostic in the status.
    fn index_diagnostics(&mut self) {
        // Input may edit the document while the current frame still uses the old index.
        if self.diagnostics.is_empty()
            && self.structure.orphans.is_empty()
            && self.lint_diagnostics.is_empty()
            && self.diagnostic_index.lines.is_empty()
        {
            return;
        }
        let mut index = DiagnosticIndex::default();
        for (line, message) in &self.diagnostics {
            index.lines.push((*line, DiagnosticSeverity::Error));
            index.by_line.entry(*line).or_insert_with(|| LineDiagEntry {
                severity: DiagnosticSeverity::Error,
                message: message.clone(),
                highlight_row: false,
                inline_badge: None,
            });
        }
        for (line, _, label) in &self.structure.orphans {
            index.lines.push((*line, DiagnosticSeverity::Error));
            index.by_line.entry(*line).or_insert_with(|| LineDiagEntry {
                severity: DiagnosticSeverity::Error,
                message: format!("未匹配的闭合标签 {label}"),
                highlight_row: false,
                inline_badge: None,
            });
        }
        for diag in &self.lint_diagnostics {
            index.lines.push((diag.line, diag.severity));
            index
                .by_line
                .entry(diag.line)
                .and_modify(|existing| {
                    if diag.severity == DiagnosticSeverity::Error {
                        existing.severity = DiagnosticSeverity::Error;
                    }
                    existing.highlight_row |= diag.highlight_row;
                    if existing.inline_badge.is_none() {
                        existing.inline_badge.clone_from(&diag.inline_badge);
                    }
                })
                .or_insert_with(|| LineDiagEntry {
                    severity: diag.severity,
                    message: diag.message.clone(),
                    highlight_row: diag.highlight_row,
                    inline_badge: diag.inline_badge.clone(),
                });
        }
        index.lines.sort_unstable_by_key(|&(line, _)| line);
        self.diagnostic_index = Arc::new(index);
    }

    /// Render alongside the file path, without reserving another row above the canvas.
    pub(crate) fn render_edit_actions(
        &mut self,
        ui: &mut Ui<'_>,
        compact: bool,
        compact_status: bool,
        is_lst: bool,
    ) -> EditorOutput {
        let mut output = EditorOutput::default();
        let check = ui
            .button("检查")
            .icon(IconName::ShieldCheck)
            .ghost()
            .small()
            .tooltip(if is_lst {
                "检查 .lst 重复注册物品与不存在的注册项，以及脚本语法/编码"
            } else {
                "检查脚本语法或编码无损性"
            });
        output.check_requested = if compact { check.icon_only() } else { check }.clicked();
        let more = ui
            .button("编辑操作")
            .ghost()
            .small()
            .icon(IconName::More)
            .icon_only()
            .tooltip("编辑操作 · 内联书签、悬浮注释、折叠与格式化")
            .response();
        ui.dropdown_menu(&more).children(|ui| {
            if ui
                .menu_item("内联书签")
                .icon(IconName::Bookmark)
                .checked(self.show_inlay_bookmarks)
                .clicked()
            {
                self.show_inlay_bookmarks = !self.show_inlay_bookmarks;
                output.inlay_toggled = true;
            }
            output.hover_changed = hover_menu(
                ui,
                &mut self.show_hover_cards,
                &mut self.hover_requires_ctrl,
            );
            if !self.fold_map.is_empty() {
                ui.menu_separator();
                if ui
                    .menu_item("全部折叠")
                    .disabled(self.folded.len() == self.fold_map.len())
                    .clicked()
                {
                    self.fold_all();
                }
                if ui
                    .menu_item("全部展开")
                    .disabled(self.folded.is_empty())
                    .clicked()
                {
                    self.unfold_all();
                }
            }
            if !self.read_only {
                ui.menu_separator();
                if ui.menu_item("格式化缩进").icon(IconName::Format).clicked() {
                    output.format_requested = true;
                }
            }
            if compact_status {
                ui.menu_separator();
                ui.menu_label(format_args!("编辑器字号 {} px", self.font_size as u32));
                if ui.menu_item("缩小字号").clicked() {
                    self.adjust_font_size(-1.0);
                }
                if ui.menu_item("放大字号").clicked() {
                    self.adjust_font_size(1.0);
                }
            }
        });
        output
    }

    fn prepare_command_bars(&mut self, ui: &Ui<'_>) {
        let cmds = std::mem::take(&mut self.pending);
        if !cmds.is_empty() {
            self.completion = None;
            self.popup_press = None;
        }
        if !cmds.is_empty() || self.completion.is_some() {
            self.hover.dismiss(ui.input().pointer);
        }
        for cmd in cmds {
            match cmd {
                EditorCmd::Find | EditorCmd::Replace => {
                    self.symbols.open = false;
                    self.goto_open = false;
                    self.find.open = true;
                    self.find.replace_mode = cmd == EditorCmd::Replace;
                    self.find.focus_query = true;
                    let (a, b) = self.sel.range();
                    if a.line == b.line
                        && a.col < b.col
                        && self.find.section.is_none()
                        && self.selection_origin != SelectionOrigin::Find
                    {
                        self.find.query = self.buf.slice(a, b);
                        self.find.select_first = true;
                    }
                }
                EditorCmd::GotoLine => {
                    self.symbols.open = false;
                    if self.find.open {
                        self.close_find();
                    }
                    self.goto_open = true;
                    self.goto_focus = true;
                    self.goto_text = (self.sel.caret.line + 1).to_string();
                }
                EditorCmd::GotoSymbol => {
                    self.goto_open = false;
                    if self.find.open {
                        self.close_find();
                    }
                    self.symbols.open = true;
                    self.symbols.focus = true;
                    self.symbols.query.clear();
                    self.symbols.selected = 0;
                    self.symbols.version = None;
                }
                other => self.pending.push(other),
            }
        }
    }

    fn run_canvas_commands(&mut self, ctx: &EditorCtx<'_>, now_ms: u64, output: &mut EditorOutput) {
        for cmd in std::mem::take(&mut self.pending) {
            match cmd {
                EditorCmd::Find
                | EditorCmd::Replace
                | EditorCmd::GotoLine
                | EditorCmd::GotoSymbol => unreachable!("handled before drawing input bars"),
                EditorCmd::EditTagBookmark => {
                    if let Some(norm) = self.active_tag_norm() {
                        output.edit_tag_bookmark = Some(norm);
                    }
                }
                EditorCmd::ToggleComment => self.toggle_comment(now_ms),
                EditorCmd::DuplicateLine => self.duplicate_line(now_ms),
                EditorCmd::DeleteLine => self.delete_line(now_ms),
                EditorCmd::MoveLineUp => self.move_lines(true, now_ms),
                EditorCmd::MoveLineDown => self.move_lines(false, now_ms),
                EditorCmd::FoldAtCaret => {
                    let bc = self.structure.breadcrumb(self.sel.caret.line);
                    if let Some(&sec_idx) = bc.iter().rev().find(|&&i| {
                        let s = &self.structure.sections[i];
                        s.end_line > s.line
                    }) {
                        let start = self.structure.sections[sec_idx].line;
                        if !self.folded.contains(&start) {
                            self.toggle_fold_at_line(start);
                        }
                    }
                }
                EditorCmd::UnfoldAtCaret => {
                    let line = self.sel.caret.line;
                    if self.folded.contains(&line) {
                        self.toggle_fold_at_line(line);
                    } else {
                        self.unfold_containing(line);
                    }
                }
                EditorCmd::FoldAll => self.fold_all(),
                EditorCmd::UnfoldAll => self.unfold_all(),
                EditorCmd::Complete => self.trigger_completion(ctx),
                EditorCmd::ZoomIn => self.adjust_font_size(1.0),
                EditorCmd::ZoomOut => self.adjust_font_size(-1.0),
                EditorCmd::ZoomReset => self.reset_font_size(),
            }
        }
    }

    fn metrics(&self, ui: &Ui<'_>) -> EditorMetrics {
        let font = Font::mono(self.font_size);
        let fm = ui.font_system().metrics(font);
        let digits = self.buf.line_count().max(1).to_string().len().max(3);
        let cell = fm.cell.max(6.5);
        EditorMetrics {
            font,
            line_h: (fm.ascent + fm.descent + 6.0).round().max(16.0),
            cell,
            gutter_w: (digits as f32) * cell + 30.0,
        }
    }

    pub(crate) fn scroll_fraction(&self) -> Option<f32> {
        (self.max_scroll_y > 0.0).then(|| (self.scroll_y / self.max_scroll_y).clamp(0.0, 1.0))
    }

    pub(crate) fn follow_scroll(&mut self, source: &Self) -> bool {
        let Some(fraction) = source.scroll_fraction() else {
            return false;
        };
        let y = fraction * self.max_scroll_y;
        if (y - self.scroll_y).abs() < 0.5 {
            return false;
        }
        self.scroll_y = y;
        true
    }

    fn scroll_wheel(&mut self, ui: &Ui<'_>) {
        let input = ui.input();
        if input.shift && !self.word_wrap {
            self.scroll_x = (self.scroll_x + input.scroll).max(0.0);
        } else {
            self.scroll_y = (self.scroll_y + input.scroll).clamp(0.0, self.max_scroll_y);
            if !self.word_wrap {
                self.scroll_x = (self.scroll_x + input.scroll_x).max(0.0);
            }
        }
    }

    /// Use the same layout and scroll state as the editable view. Do not run
    /// keyboard, IME, selection or hover handlers on a parked document.
    pub(crate) fn show_preview(
        &mut self,
        ui: &mut Ui<'_>,
        palette: crate::ui::theme::EditorPalette,
    ) -> bool {
        let ctx = EditorCtx {
            palette,
            hover: &|_, _, _| None,
            tag_summary: &|_, _| None,
            completions: &|_, _| Vec::new(),
            resolve_path: &|_, _| None,
            lst_entries: None,
            status_note: None,
        };
        let m = self.metrics(ui);
        let diagnostics = self.diagnostic_index.clone();
        let minimap =
            self.show_minimap && ui.available_width() >= 215.0 * ui.theme().text_scale.max(1.0);
        ui.row().fill().gap(0).overflow_hidden().children(|ui| {
            let resp = self.render_editor_canvas(
                ui,
                &ctx,
                m,
                0,
                &diagnostics.by_line,
                paint::CanvasMode::Preview,
            );
            if self.last_rect != resp.rect() {
                ui.request_repaint();
            }
            self.last_rect = resp.rect();
            if resp.hovered() && (ui.input().scroll != 0.0 || ui.input().scroll_x != 0.0) {
                self.scroll_wheel(ui);
                ui.request_repaint();
            }
            if minimap {
                self.render_minimap(ui, palette, m.line_h, &diagnostics.lines);
            }
            resp.clicked()
        })
    }

    pub fn show(&mut self, ui: &mut Ui<'_>, ctx: &EditorCtx<'_>) -> EditorOutput {
        self.show_with_line_hints(ui, ctx, &mut |_| None)
    }

    pub(crate) fn show_with_line_hints(
        &mut self,
        ui: &mut Ui<'_>,
        ctx: &EditorCtx<'_>,
        hints: &mut dyn FnMut(usize) -> Option<String>,
    ) -> EditorOutput {
        let mut output = EditorOutput::default();
        let now_ms = ui.elapsed().as_millis() as u64;
        let prev_version = self.version;

        self.prepare_command_bars(ui);
        ui.column().fill().gap(4).children(|ui| {
            let focus_canvas =
                self.find.open && ui.key("find-bar", |ui| self.render_find_bar(ui, now_ms));
            if self.goto_open {
                ui.key("goto-bar", |ui| self.render_goto_bar(ui));
            }
            let jumped_to_symbol = self.symbols.open
                && ui.key("symbol-picker", |ui| self.render_symbol_picker(ui, ctx));

            // Only execute canvas shortcuts after the text inputs have had a
            // chance to claim focus, including during the first frame of a bar.
            self.run_canvas_commands(ctx, now_ms, &mut output);
            let m = self.metrics(ui);
            let diagnostics = self.diagnostic_index.clone();
            let diag_map = &diagnostics.by_line;
            let all_diags = &diagnostics.lines;

            let t = ui.theme();
            let active_tag = self.active_tag_norm();
            let active_tag_summary = self
                .structure
                .breadcrumb(self.sel.caret.line)
                .last()
                .and_then(|&idx| self.structure.sections.get(idx))
                .and_then(|sec| {
                    (ctx.tag_summary)(sec, self.buf.lines()).map(|s| format!("[{}] {s}", sec.norm))
                });

            let compact_status = ui.available_width() < 215.0 * t.text_scale.max(1.0);
            // Editor canvas + Minimap row
            let editor_row_style = Style::row()
                .fill()
                .gap(0)
                .rounded(t.radius)
                .border(1, t.border)
                .overflow_hidden();

            ui.container(editor_row_style).children(|ui| {
                let previous_card = self.hover_hitbox.as_ref().map(|hb| hb.card_rect);
                let resp = self.render_editor_canvas(
                    ui,
                    ctx,
                    m,
                    now_ms,
                    diag_map,
                    paint::CanvasMode::Editor(hints),
                );
                if std::mem::take(&mut self.focus_canvas) || focus_canvas || jumped_to_symbol {
                    ui.focus(&resp);
                }
                // A jump can wrap the status bar after we revealed the selection
                // using the previous canvas height. Keep that row in view without
                // pulling an already off-screen selection back during scrolling.
                if !self.sel.is_empty()
                    && resp.rect().h < self.last_rect.h
                    && let Some(row) = self.visual_row_index(self.sel.caret)
                {
                    let bottom = (row + 1) as f32 * m.line_h - self.scroll_y;
                    if bottom <= self.last_rect.h + 0.5 && bottom > resp.rect().h + 0.5 {
                        self.reveal_caret = true;
                    }
                }
                if (self.last_rect.w - resp.rect().w).abs() > 0.5
                    || (self.last_rect.h - resp.rect().h).abs() > 0.5
                {
                    ui.request_repaint();
                }
                self.last_rect = resp.rect();
                self.canvas_focused = resp.focused();
                if self.canvas_focused {
                    ui.request_repaint_after(Duration::from_millis(530));
                }
                let frame = input::InputFrame {
                    previous_card,
                    m,
                    now_ms,
                    diag_map,
                };
                if resp.secondary_clicked() {
                    self.section_menu_target = ui.input().pointer.and_then(|(_, y)| {
                        let row = ((y - resp.rect().y + self.scroll_y) / m.line_h).floor();
                        (row >= 0.0)
                            .then(|| self.visual_rows.get(row as usize))
                            .flatten()
                            .and_then(|row| self.structure.breadcrumb(row.line).last().copied())
                            .map(|index| (self.version, index))
                    });
                }
                self.handle_canvas_input(ui, &resp, ctx, &frame, &mut output);
                let mut section_action = None;
                output.locate_file = ui
                    .context_menu(&resp)
                    .children(|ui| {
                        if ui
                            .menu_item("复制所选文本")
                            .icon(IconName::Copy)
                            .disabled(!self.has_selection())
                            .clicked()
                            && let Some(text) = self.selected_text()
                        {
                            ui.copy_text(text);
                        }
                        if let Some((version, index)) = self.section_menu_target
                            && version == self.version
                        {
                            ui.menu_separator();
                            let section = &self.structure.sections[index];
                            ui.text(format!(
                                "[{}]  L{}",
                                crate::core::text::truncate_chars(&section.name, 36),
                                section.line + 1
                            ))
                            .text_sm()
                            .muted();
                            section_action =
                                self.section_menu(ui, index).map(|action| (index, action));
                        }
                        ui.menu_separator();
                        ui.menu_item("在目录树中定位当前文件")
                            .icon(IconName::Locate)
                            .clicked()
                    })
                    .unwrap_or_default();
                if let Some((index, action)) = section_action {
                    self.run_section_action(ui, index, action);
                }
                if let Some((HoverTarget::MediaRef { raw, frames, .. }, (ax, ay))) =
                    self.active_hover_target(now_ms)
                {
                    let anchor_x = (self.last_rect.x + ax).clamp(
                        self.last_rect.x + 8.0,
                        (self.last_rect.right() - 24.0).max(self.last_rect.x + 8.0),
                    );
                    let anchor_y = (self.last_rect.y + ay).clamp(
                        self.last_rect.y,
                        (self.last_rect.bottom() - m.line_h).max(self.last_rect.y),
                    );
                    output.media_hover = Some(MediaHoverRequest {
                        raw_path: raw.clone(),
                        frames: frames.clone(),
                        anchor: Rect::new(anchor_x, anchor_y, 24.0, m.line_h),
                    });
                }
                if self.show_minimap && !compact_status {
                    self.render_minimap(ui, ctx.palette, m.line_h, all_diags);
                }
            });

            // Status bar (caret, active tag bookmark summary, zoom, diagnostics)
            let cur_line = self.sel.caret.line;
            let col_chars = self.buf.line(cur_line)
                [..self.sel.caret.col.min(self.buf.line(cur_line).len())]
                .chars()
                .count()
                + 1;
            let block_drag = self.block_drag();
            let sel_chars = if self.has_selection() && self.pointer_selection.is_none() {
                let count = self.selection_char_count.unwrap_or_else(|| {
                    if self.block_selection.is_empty() {
                        let (start, end) = self.sel.range();
                        self.buf
                            .slice_parts(start, end, Some("\n"))
                            .map(|part| part.chars().count())
                            .sum()
                    } else {
                        self.block_selection
                            .iter()
                            .map(|(line, range)| {
                                self.buf.line(*line)[range.clone()].chars().count()
                            })
                            .sum()
                    }
                });
                self.selection_char_count = Some(count);
                Some(count)
            } else {
                None
            };
            let diag_count = all_diags.len();
            let next_diag_line = all_diags
                .iter()
                .map(|&(line, _)| line)
                .find(|&line| line > cur_line)
                .or_else(|| all_diags.first().map(|&(line, _)| line));
            let mut jump_diag: Option<usize> = None;

            ui.row()
                .w_fill()
                .items_center()
                .justify_between()
                .gap(8)
                .children(|ui| {
                    ui.flow()
                        .w_fill()
                        .items_center()
                        .gap_x(10)
                        .gap_y(2)
                        .children(|ui| {
                            ui.text(format_args!("行 {}, 列 {col_chars}", cur_line + 1))
                                .text_sm()
                                .mono()
                                .muted();
                            if let Some(drag) = block_drag {
                                ui.text(format_args!("列选 {} 行", drag.rows().len()))
                                    .text_sm()
                                    .muted();
                            } else if !self.block_selection.is_empty() {
                                ui.text(format_args!(
                                    "列选 {} 行 · {} 字",
                                    self.block_selection.len(),
                                    sel_chars.unwrap_or_default()
                                ))
                                .text_sm()
                                .muted();
                            } else if let Some(sel_chars) = sel_chars {
                                ui.text(format_args!("已选 {sel_chars}")).text_sm().muted();
                            } else if !self.sel.is_empty() {
                                ui.text("已选").text_sm().muted();
                            } else if !compact_status {
                                ui.text("列选")
                                    .text_sm()
                                    .muted()
                                    .tooltip("按住 Ctrl+Shift 拖动鼠标进行矩形选择");
                            }
                            if !compact_status {
                                ui.text(format_args!("共 {} 行", self.buf.line_count()))
                                    .text_sm()
                                    .muted();
                            }
                            if self.read_only || !compact_status {
                                ui.text(if self.read_only {
                                    "只读"
                                } else {
                                    "可编辑"
                                })
                                .text_sm()
                                .muted();
                            }
                            let diag_icon = if all_diags
                                .iter()
                                .any(|&(_, sev)| sev == DiagnosticSeverity::Error)
                            {
                                IconName::Error
                            } else {
                                IconName::Warning
                            };
                            if diag_count > 0
                                && ui
                                    .button(format!("{diag_count} 诊断"))
                                    .icon(diag_icon)
                                    .ghost()
                                    .small()
                                    .tooltip("跳转到下一条诊断位置")
                                    .clicked()
                            {
                                jump_diag = next_diag_line;
                            }
                            if !compact_status && let Some(ref summary) = active_tag_summary {
                                ui.text(summary)
                                    .text_sm()
                                    .muted()
                                    .truncate()
                                    .tooltip(summary);
                            }
                            if let Some(ref norm) = active_tag
                                && ui
                                    .button("编辑书签")
                                    .ghost()
                                    .small()
                                    .tooltip("编辑当前标签书签注释 (Alt+B)")
                                    .clicked()
                            {
                                output.edit_tag_bookmark = Some(norm.clone());
                            }
                            if !compact_status && let Some(note) = ctx.status_note {
                                ui.text(note).text_sm().muted().truncate().tooltip(note);
                            }
                        });
                    if !compact_status {
                        ui.row().items_center().gap(4).children(|ui| {
                            if ui
                                .button("A-")
                                .ghost()
                                .small()
                                .tooltip("缩小字号 (Ctrl+-)")
                                .clicked()
                            {
                                self.adjust_font_size(-1.0);
                            }
                            let mut size = self.font_size.round() as u8;
                            if ui
                                .number_input(&mut size, MIN_FONT_SIZE..=MAX_FONT_SIZE)
                                .no_steppers()
                                .small()
                                .w(44.0 * t.text_scale.max(1.0))
                                .aria_label("编辑器字号（px）")
                                .tooltip("编辑器字号（px）")
                                .changed()
                            {
                                self.adjust_font_size(f32::from(size) - self.font_size);
                                ui.request_repaint();
                            }
                            if ui
                                .button("A+")
                                .ghost()
                                .small()
                                .tooltip("放大字号 (Ctrl+=)")
                                .clicked()
                            {
                                self.adjust_font_size(1.0);
                            }
                        });
                    }
                });
            if let Some(dl) = jump_diag {
                self.goto_line(dl);
            }
        });

        output.changed = self.version != prev_version;
        output
    }
}

#[cfg(test)]
thread_local! { static CHAR_MEASURES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) }; }

fn measure_char(
    width_cache: &mut HashMap<char, f32>,
    ui: &Ui<'_>,
    m: EditorMetrics,
    ch: char,
) -> f32 {
    #[cfg(test)]
    CHAR_MEASURES.set(CHAR_MEASURES.get() + 1);
    if ch == '\t' {
        return m.cell * (TAB_STOPS as f32);
    }
    if ch.is_ascii() {
        return m.cell;
    }
    if let Some(&w) = width_cache.get(&ch) {
        return w;
    }
    let mut b = [0u8; 4];
    let s = ch.encode_utf8(&mut b);
    let w = ui.font_system().measure(m.font, s).max(m.cell);
    width_cache.insert(ch, w);
    w
}

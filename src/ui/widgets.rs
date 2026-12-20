// SPDX-License-Identifier: GPL-3.0-only
//! Reusable CPUI widgets and shared UI primitives decoupled from archive session logic.

pub mod code_editor;
pub(crate) mod dungeon_map;
pub mod primitives;
pub(crate) mod tile_preview;

pub use code_editor::{
    CardStyle, CodeEditor, DiagnosticSeverity, EditorCmd, EditorCtx, EditorOutput, HoverCard,
    HoverTarget, LineDiagnostic, MediaHoverRequest,
};
pub(crate) use primitives::bookmark_file_type_select;
pub use primitives::{
    card_style, empty_state, icon_btn, menu_toggle, render_bookmark_card, toggle_icon_btn,
};

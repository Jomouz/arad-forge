// SPDX-License-Identifier: GPL-3.0-only
//! Application services shared by the desktop, CLI and MCP hosts, without a GUI dependency.
//! - `session`: `WorkspaceSession` domain state, editing/formatting/checking/import/export/bookmarks
//! - `media`: `MediaPreviewService`, `ImagePacks2` auto-mounting, cached `.img`/`.ani` decoding
//! - `history`: session-level edit timeline with semantic PVF diffs & lossless multi-step rollback
//! - `jobs`: `JobRunner` starts background operations and reports their results as `AppEvent`s
//! - `mcp`: workspace tools, stdio server and desktop bridge
//! - `prefs`: lightweight user preferences & recent archives persistence

pub mod audio;
pub mod cli_progress;
pub mod diagnostics;
pub mod history;
pub mod jobs;
pub mod mcp;
pub mod media;
pub mod prefs;
pub mod session;
pub mod sound;

pub use history::{
    CheckoutAction, EditHistory, HistoryActor, HistoryKind, HistoryStep, NewHistoryStep,
    StepMutation, summarize_text_diff,
};
pub use jobs::{AppEvent, JobRunner, OpenedArchive, SavedArchive};
pub use media::{MediaPreview, MediaPreviewService, PreviewFrame};
pub use prefs::UserPrefs;
pub use session::{
    AiEditSuccess, BatchFileEdit, BookmarkOp, CheckOutcome, ENCODING_OPTIONS, EditOutcome,
    HoverInfo, HoverTone, LoadedDocument, MAX_EDITOR_BYTES, RenderedEntry, SEARCH_KIND_OPTIONS,
    StudioBookmarkRow, TextPatch, WorkspaceSession, encoding_choice_from_idx,
};

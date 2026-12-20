// SPDX-License-Identifier: GPL-3.0-only
//! Desktop shell: window state, construction, layout and CPUI frame dispatch.
//! Archive transitions, document lifecycles, commands and the MCP bridge share
//! the same `AradForgeApp` through private implementation modules.

mod archives;
mod commands;
mod documents;
mod mcp_bridge;
mod pack_watch;
mod recovery;
mod session_guard;

pub(crate) use session_guard::Transition;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use cpui::{App, AppControl, Edges, Style, Theme, ToastPosition, Ui, Window};

use crate::core::archive::Rendered;
use crate::service::diagnostics::{Diagnostics, io_fields};
use crate::service::mcp::{McpBridgeServer, McpSessionTracer, ensure_default_skill_file};
use crate::service::{AppEvent, JobRunner, UserPrefs, WorkspaceSession};
use crate::ui::keymap::Command;
use crate::ui::theme::{EditorPalette, ThemeId};
use crate::ui::views::annotation_import::Preview as AnnotationPreview;
use crate::ui::views::audio::AudioViewerState;
use crate::ui::views::compare::CompareState;
use crate::ui::views::dialogs::NativePicker;
use crate::ui::views::explorer::TagFilter;
use crate::ui::views::game_data::GameDataUi;
use crate::ui::views::lst_check::{LstAuditCache, LstCheckDialog};
use crate::ui::views::media::{HoverMediaCache, MediaViewerState, PinnedPreviews};
use crate::ui::views::palette::Palette;
use crate::ui::views::row_icons::RowIcons;
use crate::ui::views::sound::SoundPreviewState;
use crate::ui::views::workspace::DocumentGroups;
use crate::ui::widgets::{CodeEditor, MediaHoverRequest};

#[derive(Clone, Default)]
#[cfg_attr(feature = "gui", derive(serde::Serialize, serde::Deserialize))]
pub(crate) struct DocumentBase {
    pub(crate) raw: Vec<u8>,
    script: Option<String>,
}

impl DocumentBase {
    pub(crate) fn new(raw: Vec<u8>, rendered: Option<&Rendered>) -> Self {
        Self {
            raw,
            script: match rendered {
                Some(Rendered::Script { text, .. }) => Some(text.clone()),
                _ => None,
            },
        }
    }

    pub(crate) fn matches(&self, session: &WorkspaceSession) -> bool {
        self.raw == session.selected_raw
            && self.script.as_deref()
                == match &session.rendered {
                    Some(Rendered::Script { text, .. }) => Some(text.as_str()),
                    _ => None,
                }
    }
}

/// State for the Annotation & Left/Right Convenience Studio sheet.
#[derive(Default)]
pub(crate) struct StudioUiState {
    pub tab: usize,
    pub tag_filter: String,
    pub tag_source: usize,
    pub new_tag: String,
    pub new_tag_scope: String,
    pub new_tag_ext: Option<String>,
    pub new_tag_comment: String,
    pub note_kind: usize,
    pub note_path: String,
    pub note_text: String,
    pub note_filter: String,
    pub import_replace: bool,
    pub cache_dir_input: String,
    pub cache_dir_synced: bool,
    pub cache_usage: Option<(PathBuf, crate::core::game_data::CacheUsage)>,
}

/// Native results and modal input belong to the window that initiated them,
/// even if another document group has since become active.
#[derive(Default)]
pub(crate) struct WindowDialogs {
    pub studio: StudioUiState,
    pub preview: Option<Box<AnnotationPreview>>,
    pub picker: Option<NativePicker>,
    pub picker_serial: u64,
    pub view_result: Option<(&'static str, u64)>,
    closing_tabs: Vec<(String, Option<u64>)>,
    pub editing_tag: Option<String>,
    pub editing_tag_scope_idx: usize,
    pub editing_tag_ext: Option<String>,
    pub editing_tag_comment: String,
    pub lst_check: Option<Box<LstCheckDialog>>,
    pub image_directory: Option<crate::ui::views::media::ImageDirectoryDialog>,
}

enum MainAction {
    Command(Command),
    Open(PathBuf),
}

#[derive(Default)]
pub(crate) struct QuickDialogState {
    pub batch: Option<Box<crate::ui::views::batch::BatchDialog>>,
    pub tree_op: Option<crate::ui::views::tree_ops::TreeOpDialog>,
    pub tree_clipboard: Option<crate::ui::views::tree_ops::ExplorerClipboard>,
    pub lst_code_cache: crate::ui::views::tree_ops::LstCodeCache,
    windows: [WindowDialogs; 2],
    pub editing_tree_note: Option<(bool, String)>,
    pub editing_tree_note_text: String,
    pub pending_close_confirm: bool,
    pending_main_action: Option<MainAction>,
    pub force_close_window: bool,
    pub pending_open_studio: Option<usize>,
    pub pending_open_about: bool,
    pub pending_open_diagnostics: bool,
    pub(crate) dropped_archive: Option<PendingArchiveDrop>,
}

impl QuickDialogState {
    pub(crate) fn window(&mut self, window: Window) -> &mut WindowDialogs {
        &mut self.windows[usize::from(window == DocumentGroups::window())]
    }
}

pub(crate) struct PendingArchiveDrop {
    pub(crate) window: Window,
    pub(crate) path: PathBuf,
    pub(crate) approval: ArchiveDropApproval,
}

#[derive(Hash, PartialEq, Eq)]
pub(crate) struct ArchiveDropApproval {
    history_revision: u64,
    form_stamp: u64,
    draft_versions: Vec<u64>,
    unsaved_archive: bool,
}

impl ArchiveDropApproval {
    pub(crate) fn has_changes(&self) -> bool {
        !self.draft_versions.is_empty() || self.form_stamp != 0 || self.unsaved_archive
    }
}

/// State for hover media preview overlay and interactive `.img`/`.ani` workbench viewer.
#[derive(Default)]
pub(crate) struct MediaUiState {
    pack_watch: Option<pack_watch::PackWatch>,
    pub active_hover: Option<MediaHoverRequest>,
    pub hover_page: usize,
    pub hover_gap_until: Option<Duration>,
    pub editor_hover: Option<MediaHoverRequest>,
    pub hover_cache: Option<HoverMediaCache>,
    pub pinned: PinnedPreviews,
    pub viewer: MediaViewerState,
    pub row_icons: RowIcons,
    pub map_tiles: crate::ui::widgets::dungeon_map::MapTiles,
    pub tile_preview: crate::ui::widgets::tile_preview::TilePreview,
    pub audio: AudioViewerState,
    pub sound: SoundPreviewState,
}

/// State for the built-in MCP live bridge, generated Skill path, and bottom-right AI Assist UI.
#[derive(Default)]
pub(crate) struct AiAssistUiState {
    pub bridge: Option<McpBridgeServer>,
    pub mcp_start_failed: bool,
    pub tracer: Option<McpSessionTracer>,
    pub skill_path: Option<PathBuf>,
    pub exe_path: Option<PathBuf>,
    pub copy_feedback: Option<(&'static str, Duration)>,
    pub prompt_scenario: usize,
    pub history_ai_only: bool,
    pub pending_open_dialog: bool,
    pub pending_toasts: Vec<String>,
    pub recent_mcp_calls: Vec<String>,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum TreeReveal {
    #[default]
    Idle,
    Requested,
    AfterLayout(u8),
}

#[derive(Clone, Debug)]
pub(crate) struct MemoryReadout {
    pub(crate) sampled_at: std::time::Duration,
    pub(crate) rss_bytes: usize,
    pub(crate) label: String,
    pub(crate) tooltip: String,
}

pub struct AradForgeApp {
    /// Headless domain session (archive, tree, tags, annotations, open tabs, edit history, search).
    pub session: WorkspaceSession,
    /// Background task runner emitting `AppEvent`s.
    pub jobs: JobRunner,
    pub(crate) diagnostics: Diagnostics,
    /// Interactive PVF code editor widget state.
    pub editor: CodeEditor,
    /// Persisted shell preferences (theme, layout, image packs path, recent archives).
    pub prefs: UserPrefs,

    // Theme & view layout state
    pub theme_id: ThemeId,
    pub show_left: bool,
    pub show_right: bool,
    pub compact_ui: bool,
    pub left_pane_width: f32,
    pub right_pane_width: f32,
    theme_dirty: bool,
    pub(crate) narrow_left: bool,
    pub(crate) narrow_right: bool,

    // Pure UI presentation state
    pub active_tab: usize,
    pub(crate) last_selected_tab: Option<String>,
    pub(crate) document_groups: DocumentGroups,
    pub(crate) tree_reveal: TreeReveal,
    pub(crate) located_tree_dir: Option<String>,
    pub left_mode: usize,
    pub right_tab: usize,
    pub tag_filter: String,
    pub path_input: String,
    pub dirty: bool,

    pub(crate) dialogs: QuickDialogState,
    #[cfg(any(windows, target_os = "macos"))]
    pub(crate) archive_drags: super::views::archive_drag::ArchiveDrags,
    pub(crate) lst_audit: LstAuditCache,
    pub(crate) media: MediaUiState,
    pub(crate) game_data: GameDataUi,
    pub(crate) palette: Palette,
    pub(crate) compare: CompareState,
    pub(crate) ai: AiAssistUiState,
    pub(crate) tag_filter_cache: Option<TagFilter>,
    pub(crate) enable_live_services: bool,
    pub(crate) last_loaded_path: Option<String>,
    pub(crate) draft_base: Option<DocumentBase>,
    pending_document_line: Option<(String, usize)>,
    pending_archive_open: Option<PathBuf>,
    guard: session_guard::SessionGuard,
    recovery: recovery::Recovery,
    pub(crate) memory_readout: Option<MemoryReadout>,
}

impl Default for AradForgeApp {
    fn default() -> Self {
        Self::new()
    }
}

impl AradForgeApp {
    pub fn new() -> Self {
        let diagnostics = Diagnostics::production();
        diagnostics.started("gui");
        Self::with_diagnostics(diagnostics)
    }

    pub fn with_diagnostics(diagnostics: Diagnostics) -> Self {
        let prefs = UserPrefs::load();
        let session = WorkspaceSession::new();
        Self::build(prefs, session, true, diagnostics)
    }

    /// Creates an app instance from explicit preferences (used by deterministic offscreen tests).
    pub fn with_prefs(prefs: UserPrefs) -> Self {
        let session = WorkspaceSession::new_ephemeral();
        let diagnostics = Diagnostics::in_memory();
        diagnostics.started("gui_offscreen");
        Self::build(prefs, session, false, diagnostics)
    }

    fn build(
        prefs: UserPrefs,
        mut session: WorkspaceSession,
        enable_live_services: bool,
        diagnostics: Diagnostics,
    ) -> Self {
        session.enable_background_string_tables();
        let theme_id = ThemeId::from_id_str(&prefs.theme_id);
        let mut editor = CodeEditor::new();
        let right_cfg = &session.annotations.right;
        editor.show_inlay_bookmarks = right_cfg.show_inlay_bookmarks;
        editor.show_minimap = right_cfg.show_minimap;
        editor.show_indent_guides = right_cfg.show_indent_guides;
        editor.show_tab_markers = right_cfg.show_tab_markers;
        editor.word_wrap = right_cfg.word_wrap;
        editor.show_hover_cards = right_cfg.show_hover_cards;
        editor.hover_requires_ctrl = right_cfg.hover_requires_ctrl;
        editor.show_media_hover = right_cfg.show_media_hover;

        let default_right_tab = right_cfg.default_right_tab.min(3);
        if !prefs.image_packs_dir.is_empty() {
            session.configured_image_packs = Some(PathBuf::from(&prefs.image_packs_dir));
        }
        if enable_live_services {
            crate::core::game_data::apply_cache_config(crate::core::game_data::IndexCacheConfig {
                enabled: prefs.index_cache_enabled,
                custom_dir: prefs.index_cache_dir.clone(),
            });
        }

        let ai = if enable_live_services {
            let skill_path = ensure_default_skill_file();
            diagnostics.outcome("mcp.skill_file", skill_path.is_some(), []);
            AiAssistUiState {
                tracer: McpSessionTracer::new_default("http", None),
                skill_path,
                exe_path: std::env::current_exe().ok(),
                ..AiAssistUiState::default()
            }
        } else {
            AiAssistUiState::default()
        };

        Self {
            session,
            jobs: JobRunner::with_diagnostics(diagnostics.clone()),
            diagnostics,
            editor,
            theme_id,
            show_left: prefs.show_left,
            show_right: prefs.show_right,
            compact_ui: prefs.compact_ui,
            left_pane_width: prefs.left_width,
            right_pane_width: prefs.right_width,
            theme_dirty: true,
            narrow_left: false,
            narrow_right: false,
            media: MediaUiState {
                audio: AudioViewerState::with_volume(prefs.preview_volume),
                ..Default::default()
            },
            prefs,
            active_tab: 0,
            last_selected_tab: None,
            document_groups: DocumentGroups::default(),
            tree_reveal: TreeReveal::Idle,
            located_tree_dir: None,
            left_mode: 0,
            right_tab: default_right_tab,
            tag_filter: String::new(),
            path_input: String::new(),
            dirty: false,
            dialogs: QuickDialogState::default(),
            #[cfg(any(windows, target_os = "macos"))]
            archive_drags: Default::default(),
            lst_audit: LstAuditCache::default(),
            game_data: Default::default(),
            compare: Default::default(),
            palette: Default::default(),
            ai,
            tag_filter_cache: None,
            enable_live_services,
            last_loaded_path: None,
            draft_base: None,
            pending_document_line: None,
            pending_archive_open: None,
            guard: Default::default(),
            recovery: recovery::Recovery::production(enable_live_services),
            memory_readout: None,
        }
    }

    pub fn current_cpui_theme(&self) -> Theme {
        self.theme_id.cpui_theme(self.compact_ui)
    }

    pub fn current_editor_palette(&self, th: &Theme) -> EditorPalette {
        self.theme_id.editor_palette(th)
    }

    pub fn set_theme(&mut self, id: ThemeId) {
        self.theme_id = id;
        self.theme_dirty = true;
        self.persist_prefs();
    }

    pub fn toggle_theme_polarity(&mut self) {
        self.set_theme(self.theme_id.toggle_polarity());
    }

    pub fn set_compact_ui(&mut self, compact: bool) {
        self.compact_ui = compact;
        self.theme_dirty = true;
        self.persist_prefs();
    }

    pub fn set_layout_preset(&mut self, show_left: bool, show_right: bool) {
        self.narrow_left = show_left;
        self.narrow_right = show_right;
        self.show_left = show_left;
        self.show_right = show_right;
        self.persist_prefs();
    }

    pub fn reset_layout(&mut self) {
        self.narrow_left = false;
        self.narrow_right = false;
        self.show_left = true;
        self.show_right = true;
        self.left_pane_width = 270.0;
        self.right_pane_width = 290.0;
        self.compact_ui = false;
        self.theme_dirty = true;
        let result = self.session.reset_convenience_defaults();
        self.diagnostics
            .outcome("settings.reset_layout", result.is_ok(), []);
        self.sync_convenience_to_ui();
        self.persist_prefs();
    }

    /// Synchronizes `session.annotations.{left,right}` into live editor/media flags.
    pub(crate) fn sync_convenience_to_ui(&mut self) {
        let r = &self.session.annotations.right;
        self.editor.show_inlay_bookmarks = r.show_inlay_bookmarks;
        self.editor.show_minimap = r.show_minimap;
        self.editor.show_indent_guides = r.show_indent_guides;
        self.editor.show_tab_markers = r.show_tab_markers;
        self.editor.word_wrap = r.word_wrap;
        self.editor.show_hover_cards = r.show_hover_cards;
        self.editor.hover_requires_ctrl = r.hover_requires_ctrl;
        self.editor.show_media_hover = r.show_media_hover;
        if !r.show_media_hover {
            self.clear_media_hover();
        }
    }

    /// Persists convenience changes to `annotations.json`.
    pub(crate) fn commit_convenience_change(&mut self) {
        self.sync_convenience_to_ui();
        self.persist_annotations();
    }

    fn persist_annotations(&mut self) {
        if self.session.save_annotations().is_err() {
            self.diagnostics
                .outcome("settings.save_annotations", false, []);
        }
    }

    pub(crate) fn persist_prefs(&mut self) {
        self.prefs.theme_id = self.theme_id.id_str().to_owned();
        self.prefs.show_left = self.show_left;
        self.prefs.show_right = self.show_right;
        self.prefs.compact_ui = self.compact_ui;
        self.prefs.left_width = self.left_pane_width;
        self.prefs.right_width = self.right_pane_width;
        self.save_prefs();
    }

    pub(crate) fn save_prefs(&self) {
        if self.enable_live_services
            && let Err(error) = self.prefs.save_result()
        {
            self.diagnostics
                .outcome("settings.save_preferences", false, io_fields(&error));
        }
    }

    pub(crate) fn sync_index_cache_config(&self) {
        if self.enable_live_services {
            crate::core::game_data::apply_cache_config(crate::core::game_data::IndexCacheConfig {
                enabled: self.prefs.index_cache_enabled,
                custom_dir: self.prefs.index_cache_dir.clone(),
            });
        }
        self.save_prefs();
    }

    pub(crate) fn start_verify_background(&mut self, ui: &Ui<'_>) {
        let Some(src) = self.session.source_clone() else {
            return;
        };
        if self.jobs.is_verifying() {
            return;
        }
        self.session.logs.push("[校验] 开始完整性校验…".into());
        let waker = ui.waker();
        self.jobs.spawn_verify(src, move || waker.wake());
    }

    pub(crate) fn start_search_background(&mut self, ui: &Ui<'_>) {
        if self.jobs.is_searching() {
            return;
        }
        let Some(src) = self.session.source_clone() else {
            return;
        };
        let Some((queries, exclude)) = self.session.explorer_search() else {
            return;
        };
        let waker = ui.waker();
        self.jobs.spawn_queries(
            src,
            queries,
            exclude,
            Some(self.session.history.revision()),
            Some(self.session.encoding_revision),
            move || waker.wake(),
        );
    }

    fn poll_events(&mut self, ui: &mut Ui<'_>) {
        if self.theme_dirty {
            ui.set_theme(Theme {
                motion: ui.theme().motion,
                ..self.current_cpui_theme()
            });
            ui.set_toast_position(ToastPosition::TopCenter);
            ui.set_toast_insets(Edges {
                top: 44.0,
                ..Edges::default()
            });
            self.theme_dirty = false;
        }

        if std::mem::take(&mut self.dialogs.pending_close_confirm) {
            self.show_quit_prompt(ui);
        }
        if let Some(tab) = self.dialogs.pending_open_studio.take() {
            self.open_annotations_studio(ui, tab);
        }
        if std::mem::take(&mut self.ai.pending_open_dialog) {
            ui.open_dialog("ai-assist");
        }
        if let Some(init_path) = self.pending_archive_open.take() {
            self.start_open_background(ui, init_path);
        }

        self.process_mcp_requests();
        for msg in std::mem::take(&mut self.ai.pending_toasts) {
            ui.toast(msg);
        }
        #[cfg(any(windows, target_os = "macos"))]
        if let Some(error) = self.archive_drags.take_error() {
            ui.toast(format!("拖出文件失败：{error}"));
        }

        for event in self.jobs.poll() {
            match event {
                AppEvent::ArchiveOpened(Ok(opened)) => {
                    if self.approve_open(ui) {
                        self.install_opened_archive(ui, opened);
                    }
                }
                event => {
                    match &event {
                        AppEvent::ArchiveOpened(Err(_))
                        | AppEvent::BackgroundFailed {
                            operation: "archive.open",
                            ..
                        } => self.guard.opening = None,
                        AppEvent::SaveFinished(result) => self.save_finished(
                            ui,
                            result.as_ref().ok().map(|saved| saved.path.clone()),
                        ),
                        AppEvent::BackgroundFailed {
                            operation: "archive.save",
                            ..
                        } => self.save_finished(ui, None),
                        _ => {}
                    }
                    if let Some(toast) = self.session.apply_event(event) {
                        ui.toast(toast);
                    }
                }
            }
        }

        // Every job wakes CPUI on completion. Only save progress changes
        // between events; let native loading indicators schedule their own frames.
        if self.jobs.is_saving() {
            ui.request_repaint_after(Duration::from_millis(100));
        }
    }

    fn transfer_archive_drop_to_main(&mut self, window: Window) {
        if let Some(drop) = &mut self.dialogs.dropped_archive
            && drop.window == window
        {
            drop.window = Window::MAIN;
        }
    }

    fn release_floating_dialogs(&mut self) {
        let window = DocumentGroups::window();
        self.transfer_archive_drop_to_main(window);
        self.guard.release_window(window);
        // An undelivered shortcut must not open a picker after its sender closes.
        self.dialogs.pending_main_action = None;
        let dialogs = self.dialogs.window(window);
        let serial = dialogs.picker_serial;
        let previous = std::mem::take(dialogs);
        // Reopening the same window must not reuse a cancelled request's key.
        dialogs.picker_serial = serial;
        if matches!(previous.picker, Some(NativePicker::Save)) {
            // Closing the owner cancels the OS picker without a result frame.
            self.guard.cancel_save_picker();
        }
        self.media.viewer.cancel_batch_picker(window);
    }

    pub(crate) fn left_visible(&self, ui: &Ui<'_>) -> bool {
        self.show_left
            && (self.narrow_left
                || ui.window_size().0
                    >= ui.theme().text_scale
                        * if self.document_groups.is_split() {
                            960.0
                        } else {
                            670.0
                        })
    }

    pub(crate) fn right_visible(&self, ui: &Ui<'_>) -> bool {
        self.show_right
            && (self.narrow_right
                || ui.window_size().0
                    >= ui.theme().text_scale
                        * if self.document_groups.is_split() {
                            1180.0
                        } else {
                            900.0
                        })
    }

    pub(crate) fn toggle_left(&mut self, ui: &Ui<'_>) {
        self.show_left = !self.left_visible(ui);
        self.narrow_left = self.show_left;
        self.persist_prefs();
    }

    pub(crate) fn toggle_right(&mut self, ui: &Ui<'_>) {
        self.show_right = !self.right_visible(ui);
        self.narrow_right = self.show_right;
        self.persist_prefs();
    }

    fn render_center_and_right(&mut self, ui: &mut Ui<'_>) {
        if !self.right_visible(ui) {
            self.render_workspace_pane(ui);
            return;
        }
        let min_center = if self.left_visible(ui) { 260.0 } else { 280.0 };
        let mut right_w = self.right_pane_width;
        ui.resizable(&mut right_w)
            .size_second()
            .min(220)
            .max(520)
            .min_rest(min_center)
            .first(|ui| {
                self.render_workspace_pane(ui);
            })
            .second(|ui| {
                self.render_inspector_pane(ui);
            });
        self.right_pane_width = right_w;
    }
}

impl App for AradForgeApp {
    fn update(&mut self, app: &mut AppControl<'_>) {
        if !app.windows().contains(&Window::MAIN) {
            self.stop_mcp_bridge();
            app.quit();
            return;
        }
        if !self.document_groups.is_floating() && app.windows().contains(&DocumentGroups::window())
        {
            self.release_floating_dialogs();
            app.close_window(DocumentGroups::window());
        }
        if self.dialogs.pending_main_action.is_some()
            && app.windows().contains(&DocumentGroups::window())
        {
            app.focus_window(Window::MAIN);
        }
        let waker = app.waker();
        self.sync_mcp_bridge_with_waker(Arc::new(move || waker.wake()));
        self.process_mcp_requests();
    }

    fn ui(&mut self, ui: &mut Ui<'_>) {
        self.handle_archive_drop(ui);
        if ui.window() == DocumentGroups::window() {
            self.poll_string_table(ui);
            let theme = self.current_cpui_theme();
            ui.with_theme(theme, |ui| {
                self.handle_actions(ui);
                self.render_pinned_previews(ui);
                self.render_floating_group(ui);
                if self.document_groups.floating_is_active() && self.active_tab != 0 {
                    self.media.audio.cancel_pending();
                }
                if self.document_groups.floating_is_active() {
                    self.render_media_hover_overlay(ui);
                }
                self.render_annotations_studio(ui);
                self.render_import_preview(ui);
                self.render_edit_tag_dialog(ui);
                self.render_lst_check_sheet(ui);
                self.render_image_directory(ui);
                self.render_close_tabs_dialog(ui);
                self.render_replace_pvf(ui);
                self.render_dropped_archive_confirmation(ui);
                self.tick_recovery(ui);
                Self::render_archive_drop_hint(ui);
            });
            return;
        }
        // Keep this in memory; the normal preference save path writes on exit.
        // CPUI's logical viewport includes interface zoom, startup size does not.
        let (w, h) = ui.window_size();
        self.prefs
            .remember_window(ui.window_maximized(), w * ui.zoom(), h * ui.zoom());
        self.poll_events(ui);
        self.poll_image_packs(ui);
        self.poll_string_table(ui);
        self.handle_actions(ui);
        self.media.audio.sync_document(self.session.media_revision);
        self.media.row_icons.prepare(&self.session);
        let theme = ui.theme();
        let chrome_theme = Theme {
            font_size_sm: (theme.font_size_sm + theme.font_size) / 2.0,
            control_height_sm: (theme.control_height_sm + 2.0).min(theme.control_height),
            ..theme
        };

        // CPUI overlays stack in declaration order. Keep comparison panels
        // above normal content, but below the menus declared by that content.
        self.render_pinned_previews(ui);
        ui.column().fill().children(|ui| {
            ui.with_theme(chrome_theme, |ui| self.render_title_bar(ui));
            ui.separator();

            ui.container(Style::column().fill().min_h(0.0).overflow_hidden())
                .children(|ui| {
                    if !self.session.is_open() {
                        self.render_welcome(ui);
                        return;
                    }

                    if self.game_data.open {
                        if !self.document_groups.floating_is_active() {
                            self.clear_media_hover();
                        }
                        self.render_game_data(ui);
                        return;
                    }

                    if self.left_visible(ui) {
                        let mut left_w = self.left_pane_width;
                        let remaining = if self.right_visible(ui) {
                            260 + 220 + 8
                        } else {
                            260
                        };
                        ui.resizable(&mut left_w)
                            .min(200)
                            .max(520)
                            .min_rest(remaining)
                            .first(|ui| {
                                ui.with_theme(chrome_theme, |ui| self.render_explorer_pane(ui))
                            })
                            .second(|ui| self.render_center_and_right(ui));
                        self.left_pane_width = left_w;
                    } else {
                        self.render_center_and_right(ui);
                    }
                });

            ui.separator();
            ui.with_theme(chrome_theme, |ui| self.render_status_bar(ui));
        });
        // A mute or stop in this frame wins over a just-finished decode.
        if self
            .media
            .sound
            .poll(ui, self.session.media_revision, self.media.audio.volume())
        {
            self.diagnostics.outcome("media.sound_preview", false, []);
        }
        self.media.row_icons.finish_frame(ui);
        if !self.document_groups.floating_is_active()
            && (self.active_tab != 0 || self.game_data.open)
        {
            self.media.audio.cancel_pending();
        }

        if !self.document_groups.floating_is_active() {
            self.render_media_hover_overlay(ui);
        }
        self.render_annotations_studio(ui);
        self.render_import_preview(ui);
        self.render_palette(ui);
        self.render_compare(ui);
        self.render_ai_assist_dialog(ui);
        self.render_about_dialog(ui);
        self.render_diagnostics_dialog(ui);
        self.render_edit_tag_dialog(ui);
        self.render_lst_check_sheet(ui);
        self.render_image_directory(ui);
        self.render_edit_tree_note_dialog(ui);
        self.render_tree_op_dialog(ui);
        self.render_batch_dialog(ui);
        self.render_close_confirm_dialog(ui);
        self.render_replace_pvf(ui);
        self.render_close_tabs_dialog(ui);
        self.render_dropped_archive_confirmation(ui);
        self.render_recovery(ui);
        self.tick_recovery(ui);
        Self::render_archive_drop_hint(ui);
        // Tabs and reference links can change the active file after the explorer rendered.
        if self.tree_reveal != TreeReveal::Idle
            && self.session.is_open()
            && self.left_visible(ui)
            && self.left_mode == 0
            && !self.game_data.open
            && self.session.search_result.is_none()
        {
            ui.request_repaint();
        }
    }

    fn close_requested(&mut self, window: Window) -> bool {
        if window == DocumentGroups::window() {
            self.release_floating_dialogs();
            self.document_groups.dock();
            return true;
        }
        if !self.dialogs.force_close_window
            && (self.has_drafts() || self.has_unsaved_archive_changes() || self.guard_busy())
        {
            self.dialogs.pending_close_confirm = true;
            return false;
        }
        let _ = self.recovery.finish();
        self.remember_workspace();
        self.persist_prefs();
        self.persist_annotations();
        true
    }
}

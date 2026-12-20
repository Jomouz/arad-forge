// SPDX-License-Identifier: GPL-3.0-only
//! Visual media presentation layer:
//! 1. Mouse-near floating `.img` / `.ani` hover preview overlay (`ui.overlay(Place::Anchored)`).
//! 2. Interactive workbench `.img` viewer (for `.npk` entries) & `.ani` live animation player.
//!
//! Hover bitmaps are composited on demand and reused across repaints and playback loops.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use cpui::{Bitmap, IconName, Rect, Style, Ui};

use crate::core::media::FramePixels;
use crate::service::MediaPreview;
use crate::service::diagnostics::{Field, count};
use crate::ui::shell::AradForgeApp;
use crate::ui::widgets::code_editor::{CROSSING_MS, MediaHoverFrames};
use crate::ui::widgets::empty_state;
use background::PreviewOptions;
pub(crate) use background::gray_matte;

const ZOOM_OPTIONS: [(usize, &str); 5] = [(0, "适应"), (1, "1x"), (2, "2x"), (3, "3x"), (4, "4x")];
const HOVER_IMAGE_MAX_SIDE: u32 = 216;
const BATCH_DIALOG: &str = "media-export-frame-batch";
const HOVER_BITMAP_BYTES: usize = 2 * 1024 * 1024;
pub(crate) const IMAGE_DIRECTORY_SHEET: &str = "image-directory";

pub(crate) struct ImageDirectoryDialog {
    directory: String,
    revision: u64,
    paths: Vec<PathBuf>,
}

impl AradForgeApp {
    pub(crate) fn open_image_directory(&mut self, ui: &mut Ui<'_>, directory: String) {
        let Some(packs) = self.session.media.packs() else {
            ui.toast("请先挂载 ImagePacks2");
            return;
        };
        let mut paths: Vec<_> = packs
            .packs_for_directory(&directory)
            .map(Path::to_owned)
            .collect();
        paths.sort_unstable();
        if paths.is_empty() {
            ui.toast("已挂载的 ImagePacks2 中没有同名 NPK");
            return;
        }
        self.dialogs.window(ui.window()).image_directory = Some(ImageDirectoryDialog {
            directory,
            revision: self.session.media.preview_revision(),
            paths,
        });
        ui.open_dialog(IMAGE_DIRECTORY_SHEET);
    }

    pub(crate) fn render_image_directory(&mut self, ui: &mut Ui<'_>) {
        let state = &mut self.dialogs.window(ui.window()).image_directory;
        if !ui.is_dialog_open(IMAGE_DIRECTORY_SHEET) {
            *state = None;
            return;
        }
        let Some(state) = state
            .as_ref()
            .filter(|dir| dir.revision == self.session.media.preview_revision())
        else {
            *state = None;
            ui.close_dialog(IMAGE_DIRECTORY_SHEET);
            return;
        };
        let mut open = None;
        let width = 540.0_f32.min(ui.window_size().0 - 16.0).max(1.0);
        let row_height = ui.theme().row_height;
        ui.sheet(IMAGE_DIRECTORY_SHEET)
            .title("贴图目录")
            .size(width)
            .children(|ui| {
                ui.column().fill().gap(8).children(|ui| {
                    ui.text(&state.directory)
                        .mono()
                        .truncate()
                        .tooltip(&state.directory);
                    ui.list(state.paths.len())
                        .fill()
                        .row_height(row_height)
                        .show(|ui, i| {
                            let path = &state.paths[i];
                            let name = path
                                .file_name()
                                .unwrap_or(path.as_os_str())
                                .to_string_lossy();
                            if ui
                                .button(name.as_ref())
                                .icon(IconName::File)
                                .ghost()
                                .small()
                                .w_fill()
                                .tooltip("打开 NPK")
                                .clicked()
                            {
                                open = Some(path.clone());
                            }
                        });
                });
            });
        if let Some(path) = open {
            ui.close_dialog(IMAGE_DIRECTORY_SHEET);
            self.start_open_background(ui, path);
        }
    }
}

/// Cached mouse-near hover media bitmaps & playback state.
pub struct HoverMediaCache {
    path: String,
    frame_index: Option<usize>,
    exact: bool,
    options: PreviewOptions,
    preview_revision: u64,
    pub preview: Arc<MediaPreview>,
    bitmaps: Vec<(usize, Bitmap)>,
    display_size: (u32, u32),
    pub frame_idx: usize,
    pub next_frame_ms: u64,
}

mod background;
mod batch;
mod hover_layout;
#[cfg(test)]
mod hover_tests;
mod pinned;
mod playback;
pub(crate) use pinned::PinnedPreviews;

#[derive(PartialEq, Eq)]
struct FrameKey {
    frame: usize,
    palette: usize,
    tight: bool,
}

/// A transparent snapshot, independent of zoom, display options and subsequent playback.
pub(crate) struct PngFrame {
    pub width: u32,
    pub height: u32,
    pub rgba: Arc<Vec<u8>>,
}

/// Interactive workbench viewer state for `.img` (NPK) and `.ani` files.
pub struct MediaViewerState {
    document: Option<(u64, u64)>,
    pub frame_idx: usize,
    pub palette_idx: usize,
    pub zoom_idx: usize,
    pub tight_crop: bool,
    pub playing: bool,
    clock: playback::FrameClock,
    playback_window: Option<cpui::Window>,
    looping: bool,
    speed: u64,
    frame_ends: Vec<u64>,
    jump: String,
    selection: String,
    pending_batch: Option<(cpui::Window, batch::Batch)>,
    batch_job: Option<batch::Job>,
    options: PreviewOptions,
    source_key: Option<FrameKey>,
    display_key: Option<(usize, PreviewOptions)>,
    pub cached_bitmap: Option<Bitmap>,
    pub cached_display_size: (f32, f32),
    /// Uncomposited transparent RGBA of the currently displayed frame (used for `导出 PNG`).
    cached_export_rgba: Option<Arc<PngFrame>>,
    pub cached_meta_line: String,
    pub cached_error: Option<String>,
    reported_decode_errors: Vec<(usize, usize, bool)>,
}

impl Default for MediaViewerState {
    fn default() -> Self {
        Self {
            document: None,
            frame_idx: 0,
            palette_idx: 0,
            zoom_idx: 0,
            tight_crop: true,
            playing: false,
            clock: playback::FrameClock::default(),
            playback_window: None,
            looping: true,
            speed: 100,
            frame_ends: Vec::new(),
            jump: String::new(),
            selection: String::new(),
            pending_batch: None,
            batch_job: None,
            options: PreviewOptions::default(),
            source_key: None,
            display_key: None,
            cached_bitmap: None,
            cached_display_size: (64.0, 64.0),
            cached_export_rgba: None,
            cached_meta_line: String::new(),
            cached_error: None,
            reported_decode_errors: Vec::new(),
        }
    }
}

impl MediaViewerState {
    // A closed window will not receive a native cancellation event. Only
    // discard its pending folder picker, never interrupt a submitted job.
    pub(crate) fn cancel_batch_picker(&mut self, window: cpui::Window) {
        self.pending_batch.take_if(|(owner, _)| *owner == window);
    }

    pub fn invalidate_bitmap(&mut self) {
        self.source_key = None;
        self.display_key = None;
        self.cached_export_rgba = None;
        self.cached_bitmap = None;
    }

    fn render_stage_and_footer(&mut self, ui: &mut Ui<'_>, empty_msg: Option<&str>) {
        ui.row()
            .w_fill()
            .items_center()
            .justify_between()
            .gap(8)
            .children(|ui| {
                ui.row().items_center().gap(10).children(|ui| {
                    self.options.controls(ui);
                    ui.text("仅影响预览").text_sm().muted();
                });
                ui.select(&mut self.zoom_idx, &ZOOM_OPTIONS)
                    .w(78)
                    .aria_label("缩放");
            });
        // Zoom and inspection options change only the display bitmap. Even an
        // uncached animation step must export the exact frame already shown.
        let key = (self.zoom_idx, self.options);
        if self.display_key != Some(key)
            && let Some(image) = &self.cached_export_rgba
        {
            (self.cached_bitmap, self.cached_display_size) = build_viewer_bitmap(
                image.width,
                image.height,
                &image.rgba,
                self.zoom_idx,
                self.options,
            );
            self.display_key = Some(key);
        }
        let t = ui.theme();
        let stage = Style::column()
            .fill()
            .justify_center()
            .items_center()
            .p(16)
            .rounded(t.radius)
            .border(1, t.border)
            .bg(t.background);
        ui.container(stage).children(|ui| {
            if let Some(ref bmp) = self.cached_bitmap {
                let (dw, dh) = self.cached_display_size;
                let frame_card = Style::row()
                    .p(10)
                    .rounded(t.radius_sm)
                    .border(1, t.border)
                    .bg(self.options.matte(t.surface));
                ui.container(frame_card).children(|ui| {
                    ui.image(bmp).size(dw, dh);
                });
            } else if let Some(ref err) = self.cached_error {
                ui.text(err).text_sm().text_color(t.warning);
            } else if let Some(msg) = empty_msg {
                ui.text(msg).text_sm().muted();
            }
        });
        ui.text(&self.cached_meta_line)
            .text_sm()
            .mono()
            .muted()
            .truncate();
    }
}

impl AradForgeApp {
    fn pick_batch_directory(&mut self, ui: &mut Ui<'_>, batch: batch::Batch) {
        if self.dialogs.window(ui.window()).pick(
            ui,
            cpui::FileDialog::open_folder().title("选择 PNG 导出目录（不覆盖已有文件）"),
            super::dialogs::NativePicker::View(BATCH_DIALOG),
        ) {
            self.media.viewer.pending_batch = Some((ui.window(), batch));
        }
    }

    // Called from the always-rendered media overlay pass, including when the
    // original tab or archive closed while the native folder picker was up.
    fn poll_batch_export(&mut self, ui: &mut Ui<'_>) {
        let viewer = &mut self.media.viewer;
        if let Some(outcome) = self
            .dialogs
            .window(ui.window())
            .view_outcome(ui, BATCH_DIALOG)
            && let Some((_, batch)) = viewer
                .pending_batch
                .take_if(|(owner, _)| *owner == ui.window())
        {
            match outcome {
                cpui::FileDialogOutcome::Chosen([dir]) => {
                    viewer.batch_job = Some(batch.start(dir.clone(), ui.waker()));
                }
                cpui::FileDialogOutcome::Unavailable => {
                    ui.toast("无法打开导出目录选择框");
                }
                _ => {}
            }
        }
        if let Some((success, message)) = viewer.batch_job.as_ref().and_then(|job| job.poll(ui)) {
            viewer.batch_job = None;
            self.diagnostics.outcome("media.export_batch", success, []);
            ui.toast(message);
        }
    }

    /// Renders the mouse-near floating `.img` / `.ani` preview card when active.
    pub(crate) fn render_media_hover_overlay(&mut self, ui: &mut Ui<'_>) {
        let editor_hover = self.media.editor_hover.take();
        let active = self.media.active_hover.take();
        // The pager belongs to the retained request. Borrow it for painting;
        // never duplicate its path and frame list just to remember the page.
        let position = std::mem::take(&mut self.media.hover_page);
        let mut gap_until = self.media.hover_gap_until.take();
        let Some(req) = active.as_ref().or(editor_hover.as_ref()) else {
            // Re-entering the same reference starts another single play, but
            // keeps the bounded bitmap cache warm.
            if let Some(cache) = &mut self.media.hover_cache {
                cache.next_frame_ms = 0;
            }
            return;
        };

        let Some((card, next_position)) = self.hover_content(ui, req, position) else {
            return;
        };
        if pointer_over_media_card(ui, req.anchor, card, &mut gap_until) {
            self.media.active_hover = active.or(editor_hover);
            self.media.hover_gap_until = gap_until;
            self.media.hover_page = next_position.unwrap_or(position);
        } else {
            if active.is_some() && editor_hover != active {
                ui.request_repaint();
            } else {
                self.media.hover_page = position;
            }
            self.media.active_hover = editor_hover;
        }
    }

    fn hover_content(
        &mut self,
        ui: &mut Ui<'_>,
        req: &crate::ui::widgets::MediaHoverRequest,
        position: usize,
    ) -> Option<(Rect, Option<usize>)> {
        let now_ms = ui.elapsed().as_millis() as u64;
        let (frame_index, img_count, exact) = match &req.frames {
            MediaHoverFrames::Records(link) => {
                if !self
                    .session
                    .selected_path
                    .as_deref()
                    .is_some_and(|p| link.accepts(p))
                {
                    return None;
                }
                let mut target = None;
                let card = hover_layout::panel(ui, req, 390.0, |ui, _, _| {
                    target = self.game_data.reference_card(
                        ui,
                        &self.session,
                        link,
                        !self.jobs.is_busy(),
                    );
                });
                if let Some(path) = target {
                    self.navigate_to(&path, 0);
                    // Binary ANI opens in the viewer by default. Text ANI has
                    // a separate playback tab after the script tab.
                    if link.placement.is_some()
                        && path.ends_with(".ani")
                        && self.session.selected_path.as_deref() == Some(&path)
                        && self.session.selected_ani.is_some()
                        && matches!(
                            self.session.rendered,
                            Some(
                                crate::core::archive::Rendered::Text { .. }
                                    | crate::core::archive::Rendered::Script { .. }
                            )
                        )
                    {
                        self.active_tab = 1;
                    }
                    ui.request_repaint();
                    return None;
                }
                return Some((card, None));
            }
            MediaHoverFrames::Adjacent(index) => (*index, 0, false),
            MediaHoverFrames::UiControl(indices) => {
                (indices.get(position).copied(), indices.len(), true)
            }
        };
        let preview_revision = self.session.media.preview_revision();
        let needs_build = self.media.hover_cache.as_ref().is_none_or(|cache| {
            cache.path != req.raw_path
                || cache.frame_index != frame_index
                || cache.exact != exact
                || cache.preview_revision != preview_revision
        });
        if needs_build {
            let preview = match (exact, frame_index) {
                (true, Some(index)) => self.session.media.preview_img_exact(&req.raw_path, index),
                (true, None) => Arc::new(MediaPreview::Unavailable {
                    title: req.raw_path.clone(),
                    reason: "未从此控件解析出可预览的 IMG 帧".into(),
                    can_open_in_pvf: None,
                }),
                (false, _) => self.session.resolve_media_hover(&req.raw_path, frame_index),
            };
            self.media.hover_cache = Some(build_hover_media_cache(
                req.raw_path.clone(),
                frame_index,
                exact,
                preview_revision,
                preview,
                self.media.viewer.options,
                now_ms,
            ));
        }

        let cache = self.media.hover_cache.as_mut()?;
        if cache.options != self.media.viewer.options {
            cache.options = self.media.viewer.options;
            cache.bitmaps.clear();
        }
        if let Some(wait) = cache.prepare_frame(now_ms) {
            ui.request_repaint_after(wait);
        }
        let preview = cache.preview.as_ref();
        let current_bitmap = cache.cached_bitmap(cache.frame_idx);
        let active_frame_idx = cache.frame_idx;

        let t = ui.theme();

        let mut pick_packs = false;
        let mut open_pvf_target: Option<String> = None;
        let mut next_position = None;
        let mut pin = false;
        let paged = img_count > 1 && !matches!(preview, MediaPreview::NeedsImagePacks { .. });
        let card = hover_layout::show(
            ui,
            req,
            preview,
            paged,
            // Keep the pager and actions in the same scroll area as the image.
            |ui, layout| {
                match (preview, paged) {
                    (_, true) => {
                        next_position = render_hover_img_pages(
                            ui,
                            preview,
                            current_bitmap,
                            layout,
                            cache.options,
                            position,
                            img_count,
                        );
                    }
                    (
                        MediaPreview::Ready {
                            title,
                            subtitle,
                            detail,
                            frames,
                            is_animation,
                            can_open_in_pvf,
                            ..
                        },
                        _,
                    ) => {
                        ui.row()
                            .w_fill()
                            .items_center()
                            .justify_between()
                            .gap(8)
                            .children(|ui| {
                                ui.text(title).text_sm().font_semibold().mono().truncate();
                                let tag = if *is_animation {
                                    format!("ANI {}/{}", active_frame_idx + 1, frames.len())
                                } else {
                                    "IMG".to_owned()
                                };
                                ui.badge(tag);
                            });
                        if let Some(bmp) = current_bitmap {
                            let stage_st = Style::row()
                                .w_fill()
                                .p(6)
                                .justify_center()
                                .items_center()
                                .rounded(t.radius_sm)
                                .border(1, t.border)
                                .bg(cache.options.matte(t.background));
                            ui.container(stage_st).children(|ui| {
                                layout.image(ui, bmp, title);
                            });
                        }
                        ui.text(subtitle).text_sm().muted().truncate();
                        if *is_animation && let Some(f) = frames.get(active_frame_idx) {
                            ui.text(&f.caption).text_sm().mono().muted().truncate();
                        } else if !detail.is_empty() {
                            ui.text(detail).text_sm().muted().truncate();
                        }
                        if let Some(target) = can_open_in_pvf {
                            ui.row().w_fill().justify_end().children(|ui| {
                                if ui
                                    .button("打开 .ani")
                                    .icon(IconName::ArrowRight)
                                    .ghost()
                                    .small()
                                    .clicked()
                                {
                                    open_pvf_target = Some(target.clone());
                                }
                            });
                        }
                    }
                    (
                        MediaPreview::NeedsImagePacks {
                            title,
                            hint,
                            can_open_in_pvf,
                        },
                        _,
                    ) => {
                        ui.row()
                            .w_fill()
                            .items_center()
                            .justify_between()
                            .gap(8)
                            .children(|ui| {
                                ui.text(title).text_sm().font_semibold().mono().truncate();
                                ui.badge("需贴图库");
                            });
                        ui.text(hint).w_fill().text_sm().muted();
                        ui.row().w_fill().flex_wrap().gap(6).children(|ui| {
                            pick_packs = layout.pack_button(ui);
                            if let Some(target) = can_open_in_pvf
                                && ui.button("打开").ghost().small().clicked()
                            {
                                open_pvf_target = Some(target.clone());
                            }
                        });
                    }
                    (
                        MediaPreview::Unavailable {
                            title,
                            reason,
                            can_open_in_pvf,
                        },
                        _,
                    ) => {
                        ui.text(title).text_sm().font_semibold().mono().truncate();
                        ui.text(reason).w_fill().text_sm().text_color(t.warning);
                        if let Some(target) = can_open_in_pvf
                            && ui.button("打开 .ani").ghost().small().clicked()
                        {
                            open_pvf_target = Some(target.clone());
                        }
                    }
                }
                // Above an anchor the card grows upwards. Keep both control rows
                // on missing pages so that the pager stays under the pointer.
                if current_bitmap.is_some() || paged {
                    layout.controls(ui, &mut self.media.viewer.options);
                    if self.media.viewer.options != cache.options {
                        ui.request_repaint();
                    }
                    pin =
                        self.media
                            .pinned
                            .pin_button(ui, cache, self.session.media.pin_revision());
                }
            },
        );

        if pin {
            self.clear_media_hover();
        } else if pick_packs {
            self.trigger_pick_image_packs_dialog(ui);
        } else if let Some(target) = open_pvf_target {
            self.navigate_to(&target, 0);
        } else {
            if next_position.is_some() {
                ui.request_repaint();
            }
            return Some((card, next_position));
        }
        ui.request_repaint();
        None
    }

    pub(crate) fn clear_media_hover(&mut self) {
        self.media.active_hover = None;
        self.media.editor_hover = None;
        self.media.hover_page = 0;
        self.media.hover_gap_until = None;
    }

    /// Interactive workbench viewer for Neople `.img` entries (e.g. inside opened `.npk` archives).
    pub(crate) fn render_img_viewer_tab(&mut self, ui: &mut Ui<'_>) {
        let Some(doc) = self.session.selected_img.as_ref() else {
            return;
        };
        let total = doc.frame_count();
        if total == 0 {
            empty_state(ui, None, "此 IMG 不包含任何帧", None);
            return;
        }

        self.media.viewer.reset_for_document(
            (self.session.media_revision, 0),
            false,
            true,
            std::iter::repeat_n(100, total),
        );
        if self.media.viewer.frame_idx >= total {
            self.media.viewer.frame_idx = 0;
        }
        let pal_count = doc.palettes.len();
        if pal_count > 0 && self.media.viewer.palette_idx >= pal_count {
            self.media.viewer.palette_idx = 0;
        }

        self.media.viewer.advance_playback(ui);
        let fidx = self.media.viewer.frame_idx;
        let pidx = self.media.viewer.palette_idx;
        let tight = self.media.viewer.tight_crop;

        let source_key = Some(FrameKey {
            frame: fidx,
            palette: pidx,
            tight,
        });
        if self.media.viewer.source_key != source_key {
            self.media.viewer.source_key = source_key;
            self.media.viewer.display_key = None;
            let raw_meta = &doc.frames[fidx];
            let decoded = if tight {
                doc.decode_frame_tight(&self.session.selected_raw, fidx, pidx)
            } else {
                doc.decode_frame_canvas(&self.session.selected_raw, fidx, pidx)
            };
            match decoded {
                Ok(img) => {
                    let link_note = raw_meta
                        .link_target()
                        .map(|t| format!("（Link → #{t}）"))
                        .unwrap_or_default();
                    self.media.viewer.cached_meta_line = format!(
                        "{}  ·  {}  ·  帧 #{fidx}{link_note}  ·  原始 {}×{}  ·  画布 {}×{}  ·  偏移 ({}, {})",
                        doc.version.label(),
                        img.format.label(),
                        img.raw_width,
                        img.raw_height,
                        img.max_width,
                        img.max_height,
                        img.key_x,
                        img.key_y
                    );
                    self.media.viewer.cached_export_rgba = Some(Arc::new(PngFrame {
                        width: img.width,
                        height: img.height,
                        rgba: Arc::new(img.rgba),
                    }));
                    self.media.viewer.cached_error = None;
                }
                Err(err) => {
                    const MAX_REPORTED_FAILURES: usize = 8;
                    let failures = &mut self.media.viewer.reported_decode_errors;
                    let key = (fidx, pidx, tight);
                    // Keep different failed frames diagnosable without flooding autoplay logs.
                    if failures.len() < MAX_REPORTED_FAILURES && !failures.contains(&key) {
                        failures.push(key);
                        self.diagnostics.outcome(
                            "media.img_decode",
                            false,
                            [
                                ("version", Field::Label(doc.version.label())),
                                ("frame", count(fidx)),
                                ("palette", count(pidx)),
                                ("tight_crop", Field::Flag(tight)),
                                ("total_frames", count(total)),
                            ],
                        );
                    }
                    self.media.viewer.cached_bitmap = None;
                    self.media.viewer.cached_export_rgba = None;
                    self.media.viewer.cached_meta_line =
                        format!("{}  ·  帧 #{fidx} / 共 {total} 帧", doc.version.label());
                    self.media.viewer.cached_error = Some(err);
                }
            }
        }

        let mut export_png = false;
        let mut batch = None;
        ui.column().fill().gap(6).children(|ui| {
            self.media.viewer.render_transport(ui);
            ui.container(Style::row().items_center().gap(6).w_fill().flex_wrap())
                .children(|ui| {
                    if pal_count > 1
                        && ui
                            .button(format!("调色板 {}/{pal_count}", pidx + 1))
                            .outline()
                            .small()
                            .tooltip("切换多调色板")
                            .clicked()
                    {
                        self.media.viewer.palette_idx = (pidx + 1) % pal_count;
                    }
                    ui.checkbox(&mut self.media.viewer.tight_crop, "裁剪空白");
                    if ui
                        .button("导出 PNG")
                        .icon(IconName::Download)
                        .outline()
                        .small()
                        .disabled(self.media.viewer.cached_export_rgba.is_none())
                        .clicked()
                    {
                        export_png = true;
                    }
                    batch = self.media.viewer.batch_controls(ui, &self.session);
                });
            self.media
                .viewer
                .render_stage_and_footer(ui, Some("此帧为空白或不可解码"));
        });

        if export_png && let Some(image) = self.media.viewer.cached_export_rgba.clone() {
            self.trigger_export_png_dialog(ui, fidx, image);
        } else if let Some(batch) = batch {
            self.pick_batch_directory(ui, batch);
        }
    }

    /// Interactive workbench live animation player for `.ani` files (both text & binary S2A5).
    pub(crate) fn render_ani_viewer_tab(&mut self, ui: &mut Ui<'_>) {
        let Some(ani) = self.session.selected_ani.as_ref() else {
            return;
        };
        let t = ui.theme();

        let Some(rendered) = self.session.selected_ani_rendered.as_ref() else {
            if self.refreshing_ani() {
                ui.text("贴图库已更新，正在重新加载动画…").text_sm().muted();
                return;
            }
            let first_img = ani
                .frames
                .iter()
                .find(|f| !f.image_path.is_empty())
                .map(|f| f.image_path.as_str())
                .unwrap_or("(无贴图引用)");
            let mut pick_packs = false;
            ui.column()
                .fill()
                .justify_center()
                .items_center()
                .gap(10)
                .children(|ui| {
                    ui.text(format_args!(
                        "已解析 {}（{} 帧，引用 {first_img}）",
                        if ani.is_binary {
                            "S2A5 二进制 ANI"
                        } else {
                            "脚本 ANI"
                        },
                        ani.frames.len()
                    ))
                    .font_medium();
                    if self.session.media.packs().is_none() {
                        ui.text("请指定客户端 ImagePacks2 目录以实时预览动画画面")
                            .text_sm()
                            .muted();
                        if ui
                            .button("指定 ImagePacks2 目录…")
                            .icon(IconName::Folder)
                            .primary()
                            .clicked()
                        {
                            pick_packs = true;
                        }
                    } else {
                        ui.text("当前 ImagePacks2 中未找到该动画引用的 .img 贴图")
                            .text_sm()
                            .text_color(t.warning);
                        if ui
                            .button("更换 ImagePacks2 目录…")
                            .icon(IconName::Folder)
                            .outline()
                            .clicked()
                        {
                            pick_packs = true;
                        }
                    }
                });
            if pick_packs {
                self.trigger_pick_image_packs_dialog(ui);
            }
            return;
        };

        let total = rendered.frames.len();
        if total == 0 {
            return;
        }
        self.media.viewer.reset_for_document(
            (
                self.session.media_revision,
                self.session.media.preview_revision(),
            ),
            total > 1,
            rendered.is_loop,
            rendered.frames.iter().map(|f| f.delay_ms),
        );
        if self.media.viewer.frame_idx >= total {
            self.media.viewer.frame_idx = 0;
        }

        self.media.viewer.advance_playback(ui);
        let fidx = self.media.viewer.frame_idx;
        let frame = &rendered.frames[fidx];

        let source_key = Some(FrameKey {
            frame: fidx,
            palette: 0,
            tight: false,
        });
        if self.media.viewer.source_key != source_key {
            self.media.viewer.source_key = source_key;
            self.media.viewer.display_key = None;
            self.media.viewer.cached_export_rgba = Some(Arc::new(PngFrame {
                width: rendered.width,
                height: rendered.height,
                rgba: frame.rgba.acquire(),
            }));
            self.media.viewer.cached_meta_line = format!(
                "{}  ·  帧 #{fidx} / 共 {} 帧  ·  延迟 {} ms  ·  画布 {}×{}  ·  源 {} #{}",
                if rendered.is_binary {
                    "二进制 ANI"
                } else {
                    "脚本 ANI"
                },
                total,
                frame.delay_ms,
                rendered.width,
                rendered.height,
                frame.source_img,
                frame.source_frame
            );
            self.media.viewer.cached_error = None;
        }

        let mut export_png = false;
        let mut batch = None;
        ui.column().fill().gap(6).children(|ui| {
            self.media.viewer.render_transport(ui);
            ui.container(Style::row().items_center().gap(6).w_fill().flex_wrap())
                .children(|ui| {
                    if ui
                        .button("导出当前帧 PNG")
                        .icon(IconName::Download)
                        .outline()
                        .small()
                        .clicked()
                    {
                        export_png = true;
                    }
                    batch = self.media.viewer.batch_controls(ui, &self.session);
                });
            self.media.viewer.render_stage_and_footer(ui, None);
        });

        if export_png && let Some(image) = self.media.viewer.cached_export_rgba.clone() {
            self.trigger_export_png_dialog(ui, fidx, image);
        } else if let Some(batch) = batch {
            self.pick_batch_directory(ui, batch);
        }
    }
}

fn render_hover_img_pages(
    ui: &mut Ui<'_>,
    preview: &MediaPreview,
    bitmap: Option<&Bitmap>,
    layout: &hover_layout::HoverLayout,
    options: PreviewOptions,
    position: usize,
    count: usize,
) -> Option<usize> {
    let (title, subtitle, detail, error) = match preview {
        MediaPreview::Ready {
            title,
            subtitle,
            detail,
            ..
        } => (title.as_str(), subtitle.as_str(), detail.as_str(), None),
        MediaPreview::Unavailable { title, reason, .. } => (title.as_str(), "", "", Some(reason)),
        MediaPreview::NeedsImagePacks { .. } => return None,
    };
    let t = ui.theme();
    ui.row()
        .w_fill()
        .items_center()
        .justify_between()
        .gap(8)
        .children(|ui| {
            ui.text(title).text_sm().font_semibold().mono().truncate();
            ui.badge("IMG");
        });
    let stage = Style::column()
        .w_fill()
        .h(layout.page_height())
        .p(6)
        .justify_center()
        .items_center()
        .rounded(t.radius_sm)
        .border(1, t.border)
        .bg(if bitmap.is_some() {
            options.matte(t.background)
        } else {
            t.background
        });
    ui.container(stage).children(|ui| {
        if let Some(bitmap) = bitmap {
            layout.image(ui, bitmap, title);
        } else if let Some(reason) = error {
            ui.text(reason)
                .w_fill()
                .text_sm()
                .text_color(t.warning)
                .line_clamp(layout.error_lines)
                .tooltip(reason);
        }
    });
    // The metadata rows keep their height when a frame is unavailable.
    ui.text(if subtitle.is_empty() { " " } else { subtitle })
        .text_sm()
        .muted()
        .truncate();
    ui.text(if detail.is_empty() { " " } else { detail })
        .text_sm()
        .muted()
        .truncate();
    render_hover_img_transport(ui, layout, position, count)
}

fn render_hover_img_transport(
    ui: &mut Ui<'_>,
    layout: &hover_layout::HoverLayout,
    position: usize,
    count: usize,
) -> Option<usize> {
    ui.row().w_fill().justify_between().gap(6).children(|ui| {
        let prev = layout.page_button(ui, "上一张", IconName::ChevronLeft, position == 0);
        ui.text(format!("{}/{count}", position + 1))
            .text_sm()
            .mono()
            .muted()
            .truncate();
        let next = layout.page_button(ui, "下一张", IconName::ChevronRight, position + 1 == count);
        if prev {
            Some(position - 1)
        } else if next {
            Some(position + 1)
        } else {
            None
        }
    })
}

fn pointer_over_media_card(
    ui: &mut Ui<'_>,
    anchor: Rect,
    card: Rect,
    gap_until: &mut Option<Duration>,
) -> bool {
    let Some((x, y)) = ui.pointer() else {
        return false;
    };
    if card.w <= 0.0 || card.h <= 0.0 {
        return false;
    }

    if card.contains(x, y) {
        *gap_until = None;
        return true;
    }
    // Allow a short crossing in either direction, but never let the gap
    // itself keep a preview alive or intercept input on the next line.
    if !(card.x..card.right()).contains(&x)
        || !((anchor.bottom()..card.y).contains(&y) || (card.bottom()..anchor.y).contains(&y))
        || ui.input().pressed
        || ui.input().cancel
        || ui.input().scroll != 0.0
        || ui.input().scroll_x != 0.0
    {
        return false;
    }
    let now = ui.elapsed();
    let until = *gap_until.get_or_insert_with(|| now + Duration::from_millis(CROSSING_MS));
    if now >= until {
        return false;
    }
    ui.request_repaint_after(until - now);
    true
}

fn build_hover_media_cache(
    path: String,
    frame_index: Option<usize>,
    exact: bool,
    preview_revision: u64,
    preview: Arc<MediaPreview>,
    options: PreviewOptions,
    now_ms: u64,
) -> HoverMediaCache {
    let mut display_size = (64, 64);
    let mut first_delay = 100u64;

    if let MediaPreview::Ready {
        width,
        height,
        frames,
        ..
    } = &*preview
        && *width > 0
        && *height > 0
    {
        let max_dim = (*width).max(*height);
        let int_scale = if max_dim <= 36 {
            3u32
        } else if max_dim <= 72 {
            2u32
        } else {
            1u32
        };
        display_size = preview_size(*width, *height, int_scale, HOVER_IMAGE_MAX_SIDE);
        if let Some(f0) = frames.first() {
            first_delay = f0.delay_ms.max(24) as u64;
        }
    }

    HoverMediaCache {
        path,
        frame_index,
        exact,
        options,
        preview_revision,
        preview,
        bitmaps: Vec::new(),
        display_size,
        frame_idx: 0,
        next_frame_ms: now_ms.saturating_add(first_delay),
    }
}

impl HoverMediaCache {
    fn cached_bitmap(&self, index: usize) -> Option<&Bitmap> {
        self.bitmaps
            .iter()
            .rev()
            .find(|(i, _)| *i == index)
            .map(|(_, bmp)| bmp)
    }

    fn render_bitmap(&self, index: usize) -> Option<Bitmap> {
        let MediaPreview::Ready {
            width,
            height,
            frames,
            ..
        } = &*self.preview
        else {
            return None;
        };
        preview_bitmap(
            &frames.get(index)?.rgba,
            (*width, *height),
            self.display_size,
            self.options,
        )
    }

    /// Advance by source frame, never by the number of resident display bitmaps.
    fn prepare_frame(&mut self, now_ms: u64) -> Option<Duration> {
        let MediaPreview::Ready {
            frames, is_loop, ..
        } = &*self.preview
        else {
            return None;
        };
        if self.next_frame_ms == 0 {
            self.frame_idx = 0;
            self.next_frame_ms = now_ms.saturating_add(u64::from(frames.first()?.delay_ms.max(24)));
        } else if can_advance(self.frame_idx, frames.len(), *is_loop)
            && now_ms >= self.next_frame_ms
        {
            self.frame_idx = (self.frame_idx + 1) % frames.len();
            let delay = u64::from(frames[self.frame_idx].delay_ms.max(24));
            self.next_frame_ms = now_ms.saturating_add(delay);
        }
        if self.cached_bitmap(self.frame_idx).is_none()
            && let Some(bitmap) = self.render_bitmap(self.frame_idx)
        {
            // All frames have the same display size. Keep the loop prefix and rotate
            // the last slot: a cyclic scan larger than an LRU would miss every time.
            if (self.bitmaps.len() + 1) * bitmap.rgba().len() > HOVER_BITMAP_BYTES {
                self.bitmaps.pop();
            }
            self.bitmaps.push((self.frame_idx, bitmap));
        }
        can_advance(self.frame_idx, frames.len(), *is_loop)
            .then(|| Duration::from_millis(self.next_frame_ms.saturating_sub(now_ms)))
    }
}

fn can_advance(index: usize, count: usize, looping: bool) -> bool {
    count > 1 && (looping || index + 1 < count)
}

fn preview_bitmap(
    source: &FramePixels,
    size: (u32, u32),
    display: (u32, u32),
    options: PreviewOptions,
) -> Option<Bitmap> {
    let rgba = source.acquire();
    let bytes = (size.0 as usize)
        .checked_mul(size.1 as usize)?
        .checked_mul(4)?;
    if bytes == 0 || rgba.len() != bytes {
        return None;
    }
    options.bitmap(size, display, &rgba)
}

fn build_viewer_bitmap(
    width: u32,
    height: u32,
    rgba: &[u8],
    zoom_idx: usize,
    options: PreviewOptions,
) -> (Option<Bitmap>, (f32, f32)) {
    if width == 0 || height == 0 {
        return (None, (64.0, 64.0));
    }
    let max_dim = width.max(height);
    let int_scale: u32 = match zoom_idx {
        1 => 1,
        2 => 2,
        3 => 3,
        4 => 4,
        _ => {
            if max_dim <= 40 {
                4
            } else if max_dim <= 80 {
                3
            } else if max_dim <= 160 {
                2
            } else {
                1
            }
        }
    };
    let size = preview_size(
        width,
        height,
        int_scale,
        if zoom_idx == 0 { 380 } else { 520 },
    );
    let bmp = options.bitmap((width, height), size, rgba);
    (bmp, (size.0 as f32, size.1 as f32))
}

fn preview_size(width: u32, height: u32, scale: u32, limit: u32) -> (u32, u32) {
    let longest = width.max(height);
    let target = longest.saturating_mul(scale).min(limit);
    let resize = |side| (u64::from(side) * u64::from(target) / u64::from(longest)).max(1) as u32;
    (resize(width), resize(height))
}

#[cfg(test)]
mod tests {
    use cpui::{Context, Offscreen};

    use super::*;
    use crate::core::archive::Source;
    use crate::core::archive::classic::ClassicPack;
    use crate::core::archive::crypto::CLASSIC_XOR_KEY;
    use crate::core::text::TextEncoding;
    use crate::service::UserPrefs;

    #[test]
    fn wide_frame_uses_a_display_sized_bitmap() {
        let rgba = [120u8, 80, 20, 255].repeat(2475 * 321);
        let (bitmap, size) = build_viewer_bitmap(2475, 321, &rgba, 0, PreviewOptions::default());
        assert_eq!(size, (380.0, 49.0));
        let bitmap = bitmap.unwrap();
        assert_eq!(bitmap.size(), (380, 49));
        assert!(
            bitmap
                .rgba()
                .as_chunks::<4>()
                .0
                .iter()
                .all(|pixel| *pixel == [120, 80, 20, 255])
        );

        let preview = Arc::new(MediaPreview::Ready {
            title: "wide.img".into(),
            subtitle: String::new(),
            detail: String::new(),
            width: 2475,
            height: 321,
            frames: vec![crate::service::media::PreviewFrame {
                rgba: rgba.into(),
                delay_ms: 0,
                caption: String::new(),
            }],
            is_animation: false,
            is_loop: false,
            can_open_in_pvf: None,
        });
        let mut cache = build_hover_media_cache(
            "wide.img".into(),
            Some(0),
            true,
            0,
            preview,
            PreviewOptions::default(),
            0,
        );
        assert_eq!(cache.prepare_frame(0), None);
        assert_eq!(cache.display_size, (216, 28));
        assert_eq!(cache.cached_bitmap(0).unwrap().size(), (216, 28));
    }

    #[test]
    fn relative_animation_hover_follows_the_selected_document() {
        use crate::ui::widgets::code_editor::{MediaHoverFrames, MediaHoverRequest};
        let script = b"[motion]\n`walk.ani`";
        let source = Source::Classic(ClassicPack::from_memory_files(
            b"Script/".to_vec(),
            1,
            CLASSIC_XOR_KEY,
            TextEncoding::UTF8,
            &[
                ("first/a.etc", script),
                ("second/b.etc", script),
                ("first/walk.ani", b"a"),
                ("second/walk.ani", b"b"),
            ],
        ));
        let mut app = AradForgeApp::with_prefs(UserPrefs::default());
        app.load_source_sync(source);
        let mut ctx = Context::new(app.current_cpui_theme());
        let mut target = Offscreen::new(960.0, 620.0, 1.0).unwrap();
        for (document, expected) in [
            ("first/a.etc", "first/walk.ani"),
            ("second/b.etc", "second/walk.ani"),
        ] {
            app.select_file(document);
            app.media.active_hover = Some(MediaHoverRequest {
                raw_path: "walk.ani".into(),
                frames: MediaHoverFrames::Adjacent(None),
                anchor: Rect::new(200.0, 200.0, 30.0, 20.0),
            });
            ctx.frame(&mut target, &mut app);
            let cache = app.media.hover_cache.as_ref().unwrap();
            let MediaPreview::Unavailable {
                can_open_in_pvf, ..
            } = &*cache.preview
            else {
                panic!("invalid test ANI should have a navigation target")
            };
            assert_eq!(can_open_in_pvf.as_deref(), Some(expected));
        }
    }

    fn bounds(ctx: &Context, label: &str) -> Option<cpui::accesskit::Rect> {
        ctx.accessibility().nodes.iter().find_map(|(_, node)| {
            (node.label() == Some(label))
                .then(|| node.bounds())
                .flatten()
        })
    }

    fn over_folder_button() -> (AradForgeApp, Context, Offscreen) {
        let path = "equipment/test.equ";
        let script = b"[icon]\n`Item/avatar/example.img`\t1\n";
        let source = Source::Classic(ClassicPack::from_memory_files(
            b"Script/".to_vec(),
            1,
            CLASSIC_XOR_KEY,
            TextEncoding::UTF8,
            &[(path, script)],
        ));
        let mut app = AradForgeApp::with_prefs(UserPrefs::default());
        app.load_source_sync(source);
        app.set_layout_preset(false, false);
        app.select_file(path);
        app.editor.show_media_hover = true;
        assert!(app.editor.text().contains("`Item/avatar/example.img`"));
        let mut ctx = Context::new(app.current_cpui_theme());
        let mut target = Offscreen::new(960.0, 620.0, 1.0).unwrap();
        ctx.set_keymap(crate::ui::default_keymap());
        ctx.frame(&mut target, &mut app);
        let editor = bounds(&ctx, "文件编辑器").expect("editor bounds");
        ctx.input.pointer = Some((editor.x0 as f32 + 130.0, editor.y0 as f32 + 32.0));
        let start = std::time::Instant::now();
        ctx.input.time = Some(start);
        ctx.frame(&mut target, &mut app);
        ctx.input.time = Some(start + Duration::from_millis(170));
        ctx.frame(&mut target, &mut app);
        let anchor = app
            .media
            .active_hover
            .as_ref()
            .map(|hover| hover.anchor)
            .expect("icon operand was hovered");
        let button_bounds = |ctx: &Context| bounds(ctx, "指定 ImagePacks2…");
        let button = button_bounds(&ctx).expect("folder button in the preview card");
        let x = ((button.x0 + button.x1) / 2.0) as f32;
        let y = ((button.y0 + button.y1) / 2.0) as f32;

        ctx.input.pointer = Some((x, anchor.bottom() + 2.0));
        for _ in 0..3 {
            ctx.frame(&mut target, &mut app);
            assert!(button_bounds(&ctx).is_some(), "preview closed in the gap");
        }
        ctx.input.pointer = Some((x, y));
        for _ in 0..3 {
            ctx.frame(&mut target, &mut app);
            assert!(
                button_bounds(&ctx).is_some(),
                "preview closed over its button"
            );
        }
        (app, ctx, target)
    }

    fn check_modal_escape(shortcut: &str, title: &str) {
        let (mut app, mut ctx, mut target) = over_folder_button();
        let mut now = std::time::Instant::now() + Duration::from_millis(200);
        let mut settle = |ctx: &mut Context, app: &mut AradForgeApp| {
            for _ in 0..5 {
                now += Duration::from_millis(50);
                ctx.input.time = Some(now);
                ctx.frame(&mut target, app);
            }
        };
        ctx.input
            .push_shortcut(cpui::Shortcut::parse(shortcut).unwrap());
        settle(&mut ctx, &mut app);
        let modal_open = |ctx: &Context| {
            ctx.accessibility()
                .nodes
                .iter()
                .any(|(_, node)| node.label() == Some(title) || node.value() == Some(title))
        };
        assert!(modal_open(&ctx), "{title} failed to open");
        assert!(
            app.media.active_hover.is_none(),
            "preview remained under the modal"
        );
        ctx.input.push_key(cpui::Key::Escape);
        settle(&mut ctx, &mut app);
        assert!(!modal_open(&ctx), "Escape was stolen by the preview");
        assert!(app.media.active_hover.is_none());
    }

    #[test]
    fn escape_closes_the_dialog_above_a_media_hover_on_the_first_press() {
        check_modal_escape("ctrl-,", "注释书签与工作台配置");
        check_modal_escape("ctrl-p", "快速打开");
    }

    #[test]
    fn media_hover_keeps_folder_button_clickable() {
        let (mut app, mut ctx, mut target) = over_folder_button();
        ctx.input.down = true;
        ctx.input.pressed = true;
        ctx.frame(&mut target, &mut app);
        ctx.input.down = false;
        ctx.input.released = true;
        let frame = ctx.frame(&mut target, &mut app);
        assert!(matches!(
            frame.file_dialog,
            Some((_, dialog)) if dialog.kind == cpui::FileDialogKind::OpenFolder
        ));
        ctx.frame(&mut target, &mut app);
        assert!(bounds(&ctx, "指定 ImagePacks2…").is_none());
    }
}

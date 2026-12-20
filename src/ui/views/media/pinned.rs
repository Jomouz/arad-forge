// SPDX-License-Identifier: GPL-3.0-only
//! Non-modal, session-local comparison panels for media previews.
use super::playback::{FrameClock, frame_ends};
use super::{FramePixels, HoverMediaCache, PreviewOptions, can_advance, preview_bitmap};
use crate::service::{MediaPreview, media::MAX_HOVER_ANI_FRAMES};
use crate::ui::shell::AradForgeApp;
use cpui::{Bitmap, IconName, Ui};
#[cfg(test)]
use std::time::Duration;

mod catalog;

// Reuse resident display-sized bitmaps; unseen steps retain only a shared plan.
#[derive(Default)]
pub(crate) struct PinnedPreviews {
    comparisons: [Option<PinnedPreview>; 2],
    catalog: Option<PinnedPreview>,
    pending: Option<catalog::Pending>,
}

enum PinImage {
    Deferred(FramePixels),
    Ready(Bitmap),
}

pub(super) struct PinnedFrames {
    steps: Vec<PinImage>,
    ends: Vec<u64>,
    source_size: (u32, u32),
    display_size: (u32, u32),
    options: PreviewOptions,
    looping: bool,
}

impl PinnedFrames {
    pub(super) fn len(&self) -> usize {
        self.steps.len()
    }

    #[cfg(test)]
    pub(super) fn delay(&self, index: usize) -> Duration {
        let start = if index == 0 { 0 } else { self.ends[index - 1] };
        Duration::from_millis(self.ends[index] - start)
    }

    pub(super) fn bitmap(&mut self, index: usize) -> Option<Bitmap> {
        let image = self.steps.get_mut(index)?;
        match image {
            PinImage::Ready(bitmap) => Some(bitmap.clone()),
            PinImage::Deferred(source) => {
                let bitmap =
                    preview_bitmap(source, self.source_size, self.display_size, self.options)?;
                *image = PinImage::Ready(bitmap.clone());
                Some(bitmap)
            }
        }
    }
}

impl HoverMediaCache {
    pub(super) fn pinned_frames(&self) -> Option<PinnedFrames> {
        let MediaPreview::Ready {
            frames,
            width,
            height,
            is_loop,
            ..
        } = &*self.preview
        else {
            return None;
        };
        let steps = frames
            .iter()
            .enumerate()
            .map(|(index, frame)| match self.cached_bitmap(index) {
                Some(bitmap) => PinImage::Ready(bitmap.clone()),
                None => PinImage::Deferred(frame.rgba.clone()),
            })
            .collect();
        Some(PinnedFrames {
            steps,
            ends: frame_ends(frames.iter().map(|f| f.delay_ms)).collect(),
            source_size: (*width, *height),
            display_size: self.display_size,
            options: self.options,
            looping: *is_loop,
        })
    }
}

impl PinnedPreviews {
    pub(crate) fn close_catalog(&mut self) {
        self.catalog = None;
        self.pending = None;
    }

    pub(super) fn pin_button(
        &mut self,
        ui: &mut Ui<'_>,
        cache: &HoverMediaCache,
        revision: u64,
    ) -> bool {
        self.pin(ui, cache, revision, None)
    }

    fn pin(
        &mut self,
        ui: &mut Ui<'_>,
        cache: &HoverMediaCache,
        revision: u64,
        transport: Option<catalog::Transport>,
    ) -> bool {
        let direct = transport.is_some();
        if cache.cached_bitmap(cache.frame_idx).is_none() {
            ui.button("固定预览")
                .icon(IconName::Pin)
                .ghost()
                .small()
                .disabled(true)
                .tooltip("此帧不可用");
            return false;
        }
        let MediaPreview::Ready {
            frames,
            subtitle,
            can_open_in_pvf,
            ..
        } = &*cache.preview
        else {
            return false;
        };
        // Compare resolved ANI paths, not their possibly identical relative references.
        let path = can_open_in_pvf.as_deref().unwrap_or(&cache.path);
        // Use stable slots so closing one panel never transfers focus or drag
        // state to the other. Re-pinning refreshes it without changing its size.
        let slot = self
            .comparisons
            .iter()
            .position(|entry| {
                entry
                    .as_ref()
                    .is_some_and(|p| p.path == path && p.frame == cache.frame_index)
            })
            .or_else(|| self.comparisons.iter().position(Option::is_none));
        let clicked = direct
            || ui
                .button("固定预览")
                .icon(IconName::Pin)
                .ghost()
                .small()
                .disabled(slot.is_none())
                .tooltip(if slot.is_some() {
                    format!(
                        "最多固定两份预览，动画仅预览前 {MAX_HOVER_ANI_FRAMES} 帧，可拖动、缩放对照"
                    )
                } else {
                    "已固定两份预览，请先关闭一份".to_owned()
                })
                .clicked();
        if !clicked {
            return false;
        }
        let (slot, entry) = if direct {
            (0, &mut self.catalog)
        } else if let Some(slot) = slot {
            (slot, &mut self.comparisons[slot])
        } else {
            return false;
        };
        let Some(snapshot) = cache.pinned_frames() else {
            return false;
        };
        let (width, _) = ui.window_size();
        let default_at = ((width - 315.0 - slot as f32 * 310.0).max(12.0), 60.0);
        let (at, size) = entry
            .as_ref()
            .map(|pin| (pin.at, pin.size))
            .unwrap_or((default_at, (300.0, if direct { 420.0 } else { 350.0 })));
        *entry = Some(PinnedPreview {
            window: ui.window(),
            at,
            size,
            path: path.to_owned(),
            frame: cache.frame_index,
            revision,
            subtitle: subtitle.clone(),
            transport,
            playing: can_advance(cache.frame_idx, frames.len(), snapshot.looping),
            frames: snapshot,
            index: cache.frame_idx,
            clock: FrameClock::running_until(ui.elapsed().as_millis() as u64, cache.next_frame_ms),
        });
        true
    }
}

impl AradForgeApp {
    fn open_catalog(
        &mut self,
        ui: &mut Ui<'_>,
        path: String,
        preview: std::sync::Arc<MediaPreview>,
        transport: catalog::Transport,
    ) {
        let now = ui.elapsed().as_millis() as u64;
        let mut cache = super::build_hover_media_cache(
            path,
            None,
            false,
            self.session.media.preview_revision(),
            preview,
            self.media.viewer.options,
            now,
        );
        cache.prepare_frame(now);
        if cache.cached_bitmap(0).is_none() {
            ui.toast("动画首帧不可用");
        } else if !self.media.pinned.pin(
            ui,
            &cache,
            self.session.media.pin_revision(),
            Some(transport),
        ) {
            ui.toast("动画预览不可用");
        } else if let Some(pin) = &mut self.media.pinned.catalog {
            pin.restart_catalog();
        }
        ui.request_repaint();
    }

    pub(crate) fn render_pinned_previews(&mut self, ui: &mut Ui<'_>) {
        self.poll_batch_export(ui);
        if ui.window() == cpui::Window::MAIN {
            self.poll_catalog(ui);
        }
        let revision = self.session.media.pin_revision();
        let pinned = &mut self.media.pinned;
        if ui.window() == cpui::Window::MAIN
            && (!self.game_data.open
                || pinned.catalog.as_mut().is_some_and(|pin| {
                    pin.revision != revision || !ui.key("npc-preview", |ui| pin.show(ui))
                }))
        {
            pinned.catalog = None;
        }
        for (slot, entry) in pinned.comparisons.iter_mut().enumerate() {
            let Some(pin) = entry else { continue };
            if pin.revision != revision {
                *entry = None;
                continue;
            }
            if !self.document_groups.is_floating() && pin.window != cpui::Window::MAIN {
                pin.clock.pause();
                pin.window = cpui::Window::MAIN;
            }
            if pin.window == ui.window()
                && (ui.window() != cpui::Window::MAIN || !self.game_data.open)
                && !ui.key(("pinned-preview", slot), |ui| pin.show(ui))
            {
                *entry = None;
                ui.request_repaint();
            }
        }
    }
}

struct PinnedPreview {
    window: cpui::Window,
    at: (f32, f32),
    size: (f32, f32),
    path: String,
    frame: Option<usize>,
    revision: u64,
    subtitle: String,
    frames: PinnedFrames,
    index: usize,
    clock: FrameClock,
    playing: bool,
    transport: Option<catalog::Transport>,
}

impl PinnedPreview {
    fn show(&mut self, ui: &mut Ui<'_>) -> bool {
        if self.playing {
            let wait = self.clock.tick(
                ui.elapsed().as_millis() as u64,
                &mut self.index,
                &self.frames.ends,
                100,
                self.frames.looping,
            );
            self.playing = can_advance(self.index, self.frames.len(), self.frames.looping);
            if let Some(wait) = wait.filter(|_| self.playing) {
                ui.request_repaint_after(wait);
            }
        }
        let start = self.transport.as_ref().map_or(0, |t| t.start);
        let Some(image) = self.frames.bitmap(start + self.index) else {
            return false;
        };
        let (w, h) = image.size();
        let available = (
            (self.size.0 - 40.0).max(1.0),
            self.size.1
                - (if self.transport.is_some() {
                    202.0
                } else {
                    126.0
                }) * ui.theme().text_scale,
        );
        let scale = (available.0 / w as f32)
            .min(available.1.max(64.0) / h as f32)
            .min(4.0);
        let name = self.path.rsplit(['/', '\\']).next().unwrap_or(&self.path);
        let mut restart = false;
        let (_, response) = ui
            .floating_panel(&mut self.at)
            .title(format_args!("固定预览 · {name}"))
            .resizable(&mut self.size)
            .min_size(236, if self.transport.is_some() { 292 } else { 220 })
            .closable()
            .children_with_response(|ui| {
                ui.text(&self.subtitle)
                    .text_sm()
                    .muted()
                    .truncate()
                    .tooltip(&self.path);
                let mut stage = ui.row().w_fill().justify_center();
                if self.transport.is_some() && self.frames.options.gray {
                    stage = stage.bg(super::gray_matte()).rounded(4).p(6);
                }
                stage.children(|ui| {
                    ui.image(&image)
                        .alt(&self.path)
                        .size(w as f32 * scale, h as f32 * scale);
                });
                if self.frames.len() > 1 {
                    if self.transport.as_mut().is_some_and(|t| t.controls(ui)) {
                        restart = true;
                        ui.request_repaint();
                    }
                    ui.row()
                        .w_fill()
                        .items_center()
                        .justify_center()
                        .gap(8)
                        .children(|ui| {
                            if ui
                                .button(if self.playing {
                                    "暂停预览"
                                } else {
                                    "播放预览"
                                })
                                .icon(if self.playing {
                                    IconName::Pause
                                } else {
                                    IconName::Play
                                })
                                .small()
                                .ghost()
                                .clicked()
                            {
                                self.playing = !self.playing;
                                self.clock.pause();
                                if self.playing
                                    && !can_advance(
                                        self.index,
                                        self.frames.len(),
                                        self.frames.looping,
                                    )
                                {
                                    self.index = 0;
                                    self.clock = FrameClock::default();
                                }
                                ui.request_repaint();
                            }
                            ui.text(format_args!(
                                "{}/{}",
                                self.index + 1,
                                self.frames.ends.len()
                            ))
                            .mono()
                            .text_sm();
                        });
                }
            });
        if restart {
            self.restart_catalog();
        }
        !response.closed()
    }
}

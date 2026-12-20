// SPDX-License-Identifier: GPL-3.0-only
//! Size the display, not the cached bitmap or the snapshot used by a pin.

use cpui::{Align, Bitmap, Font, IconName, Place, Rect, Side, Ui};

use super::{HOVER_IMAGE_MAX_SIDE, MediaPreview, PreviewOptions};
use crate::ui::widgets::MediaHoverRequest;

// CPUI leaves four logical pixels both at the anchor and at the window edge.
const FLOAT_GAP: f32 = 4.0;
// The padding also clears either scrollbar, without shifting the image off center.
const PADDING: f32 = 14.0;
const GAP: f32 = 6.0;
const STAGE_INSETS: f32 = 14.0;

pub(super) struct HoverLayout {
    content_width: f32,
    image_height: f32,
    stack_options: bool,
    pub(super) error_lines: u32,
}

pub(super) fn show(
    ui: &mut Ui<'_>,
    request: &MediaHoverRequest,
    preview: &MediaPreview,
    paged: bool,
    body: impl FnOnce(&mut Ui<'_>, &HoverLayout),
) -> Rect {
    panel(ui, request, 300.0, |ui, width, height| {
        let layout = HoverLayout::new(ui, width, height, preview, paged);
        body(ui, &layout);
    })
}

pub(super) fn panel(
    ui: &mut Ui<'_>,
    request: &MediaHoverRequest,
    preferred_width: f32,
    body: impl FnOnce(&mut Ui<'_>, f32, f32),
) -> Rect {
    let t = ui.theme();
    let anchor = request.anchor;
    let (w, h) = ui.window_size();
    let width = (w - 2.0 * FLOAT_GAP).min(preferred_width * t.text_scale.max(1.0));
    let height = anchor.y.max(h - anchor.bottom()).min(h) - 2.0 * FLOAT_GAP;
    if width <= 0.0 || height <= 0.0 {
        return Rect::default();
    }

    // Constrain the *whole* card to the larger side. Anchored prefers below
    // when the measured body fits, and otherwise flips without covering the line.
    let place = Place::Anchored {
        anchor,
        side: Side::Bottom,
        align: Align::Start,
    };
    let (_, response) = ui
        .overlay(place)
        .w(width)
        .bg(t.surface)
        .border(1, t.border)
        .rounded(t.radius)
        .shadow(16, 4, t.shadow)
        .children_with_response(|ui| {
            // A different reference starts at the top. Pages of this one keep
            // their offset, including when a frame cannot be decoded.
            let key = (&request.raw_path, anchor.x.to_bits(), anchor.y.to_bits());
            ui.key(key, |ui| {
                ui.scroll()
                    .both_axes()
                    .w_fill()
                    .max_h(height)
                    .p(PADDING)
                    .gap(GAP)
                    .children(|ui| body(ui, width, height));
            });
        });
    response.rect()
}

impl HoverLayout {
    fn new(ui: &Ui<'_>, width: f32, height: f32, preview: &MediaPreview, paged: bool) -> Self {
        let t = ui.theme();
        let line = |font| {
            let m = ui.font_system().metrics(font);
            (m.ascent + m.descent).ceil()
        };
        let small = line(Font::ui(t.font_size_sm)).max(line(Font::mono(t.font_size_sm)));
        let check = line(Font::ui(t.font_size)).max(t.font_size + 2.0);
        let insets = 2.0 * PADDING;
        let content_width = width - insets;
        // Nine CJK characters, two checkboxes and their gaps.
        let stack_options = content_width < 11.0 * t.font_size + 32.0;
        let mut metadata = 2.0;
        let mut buttons = 2.0; // pager and pin, even on an unavailable page
        if !paged
            && let MediaPreview::Ready {
                detail,
                is_animation,
                can_open_in_pvf,
                ..
            } = preview
        {
            if !is_animation && detail.is_empty() {
                metadata = 1.0;
            }
            if can_open_in_pvf.is_none() {
                buttons = 1.0;
            }
        }
        // Header (including badge padding), stage, metadata, options and actions.
        // Once even a small preview won't fit, scroll instead of crushing controls.
        let chrome = insets
            + small
            + 4.0
            + GAP
            + STAGE_INSETS
            + metadata * (small + GAP)
            + (if stack_options { 2.0 } else { 1.0 }) * (check + GAP)
            + buttons * (t.control_height_sm + GAP);
        // Budget two lines for a bad page even while showing a good one.
        let line_height = small.max((1.5 * t.font_size_sm).ceil());
        let minimum = if paged {
            (2.0 * line_height).max(40.0)
        } else {
            40.0
        };
        let image_height = (height - chrome)
            .max(minimum)
            .min(HOVER_IMAGE_MAX_SIDE as f32);
        Self {
            content_width,
            image_height,
            stack_options,
            error_lines: (image_height / line_height) as u32,
        }
    }

    pub(super) fn page_height(&self) -> f32 {
        self.image_height + STAGE_INSETS
    }

    pub(super) fn image(&self, ui: &mut Ui<'_>, bitmap: &Bitmap, title: &str) {
        let (w, h) = bitmap.size();
        let scale = ((self.content_width - STAGE_INSETS).max(1.0) / w as f32)
            .min(self.image_height / h as f32)
            .min(1.0);
        ui.image(bitmap)
            .alt(title)
            .size((w as f32 * scale).max(1.0), (h as f32 * scale).max(1.0));
    }

    pub(super) fn controls(&self, ui: &mut Ui<'_>, options: &mut PreviewOptions) {
        if self.stack_options {
            ui.checkbox(&mut options.gray, "灰色背景");
            ui.checkbox(&mut options.enhance, "增强半透明");
        } else {
            options.controls(ui);
        }
    }

    pub(super) fn pack_button(&self, ui: &mut Ui<'_>) -> bool {
        let label = "指定 ImagePacks2…";
        let t = ui.theme();
        let text = ui
            .font_system()
            .measure(Font::ui(t.font_size_sm), label)
            .ceil();
        let icon_and_padding = t.font_size_sm + 2.0 + 3.25 * t.spacing;
        let button = ui.button(label).icon(IconName::Folder).primary().small();
        if self.content_width < text + icon_and_padding {
            button.icon_only().tooltip(label).clicked()
        } else {
            button.clicked()
        }
    }

    pub(super) fn page_button(
        &self,
        ui: &mut Ui<'_>,
        label: &str,
        icon: IconName,
        disabled: bool,
    ) -> bool {
        let compact = self.content_width < 228.0 * ui.theme().text_scale.max(1.0);
        let button = ui
            .button(label)
            .icon(icon)
            .ghost()
            .small()
            .disabled(disabled);
        if compact {
            button.icon_only().tooltip(label).clicked()
        } else {
            button.clicked()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::service::{UserPrefs, media::PreviewFrame};
    use crate::ui::shell::AradForgeApp;
    use crate::ui::views::media::{MediaHoverFrames, build_hover_media_cache};
    use cpui::{Context, FrameOutput, Offscreen, TextScale, accesskit};

    // CPUI can run multiple layout passes per frame. Reproduce the editor's
    // request only while on the reference, never in the gap or over the card.
    struct Overlay {
        app: AradForgeApp,
        request: MediaHoverRequest,
        pages: Vec<std::sync::Arc<MediaPreview>>,
    }

    impl cpui::App for Overlay {
        fn ui(&mut self, ui: &mut Ui<'_>) {
            if ui
                .pointer()
                .is_some_and(|(x, y)| self.request.anchor.contains(x, y))
            {
                self.app.media.editor_hover = Some(self.request.clone());
            }
            // A click can also advance the page during this same frame. Supply
            // decoded data for the actual selection on each pass, never change it.
            let media = &mut self.app.media;
            let pos = media.hover_page;
            let (index, exact) = match &self.request.frames {
                MediaHoverFrames::Adjacent(index) => (*index, false),
                MediaHoverFrames::UiControl(indices) => (Some(indices[pos]), true),
                MediaHoverFrames::Records(_) => unreachable!("record cards use a separate panel"),
            };
            if media
                .hover_cache
                .as_ref()
                .is_none_or(|cache| cache.frame_index != index)
            {
                media.hover_cache = Some(build_hover_media_cache(
                    self.request.raw_path.clone(),
                    index,
                    exact,
                    self.app.session.media.preview_revision(),
                    self.pages[pos].clone(),
                    media.viewer.options,
                    0,
                ));
            }
            self.app.render_media_hover_overlay(ui);
        }
    }

    struct Scene {
        overlay: Overlay,
        ctx: Context,
        target: Offscreen,
    }

    fn ready(width: u32, height: u32, ani: bool) -> MediaPreview {
        MediaPreview::Ready {
            title: "sample".into(),
            subtitle: "subtitle".into(),
            detail: "detail".into(),
            width,
            height,
            frames: vec![PreviewFrame {
                rgba: [240, 16, 32, 255].repeat((width * height) as usize).into(),
                delay_ms: 100,
                caption: "caption".into(),
            }],
            is_animation: ani,
            is_loop: false,
            can_open_in_pvf: ani.then(|| "sample.ani".to_owned()),
        }
    }

    impl Scene {
        fn new(w: f32, h: f32, y: f32, scale: f32, frames: MediaHoverFrames) -> Self {
            let app = AradForgeApp::with_prefs(UserPrefs::default());
            let mut theme = app.current_cpui_theme();
            theme.shadow = theme.shadow.alpha(0.0);
            theme.surface = cpui::Color::hex(0x245b79);
            let mut ctx = Context::new(theme);
            ctx.set_text_scale(TextScale::Fixed(scale));
            let anchor = Rect::new(w - 30.0, y, 24.0, 20.0);
            ctx.input.pointer = Some((anchor.x, y + 10.0));
            let request = MediaHoverRequest {
                raw_path: "sample.img".into(),
                frames,
                anchor,
            };
            Self {
                overlay: Overlay {
                    app,
                    request,
                    pages: Vec::new(),
                },
                ctx,
                target: Offscreen::new(w, h, 1.0).unwrap(),
            }
        }

        fn show(&mut self, pages: impl IntoIterator<Item = MediaPreview>) {
            self.overlay.pages = pages.into_iter().map(Into::into).collect();
            self.frame();
        }

        fn frame(&mut self) -> FrameOutput {
            self.ctx.frame(&mut self.target, &mut self.overlay)
        }

        fn bounds(&self, text: &str) -> accesskit::Rect {
            self.ctx
                .accessibility()
                .nodes
                .iter()
                .find_map(|(_, node)| {
                    (node.label() == Some(text) || node.value() == Some(text))
                        .then(|| node.bounds())
                        .flatten()
                })
                .unwrap_or_else(|| panic!("missing {text}"))
        }

        fn enter(&mut self, above: bool) {
            let a = self.overlay.request.anchor;
            assert!(
                self.overlay.app.media.active_hover.is_some(),
                "editor hover missing"
            );
            // Check the actual painted card, not the computed size. AccessKit
            // also reports bounds for children clipped by a scrolling viewport.
            let shot = self.target.snapshot();
            let mut painted = false;
            for (i, &pixel) in shot.pixels.iter().enumerate() {
                if pixel == 0xff24_5b79 {
                    painted = true;
                    let x = i % shot.width as usize;
                    let y = i / shot.width as usize;
                    assert!(
                        x >= 4 && x + 4 < shot.width as usize,
                        "card outside window at {x}"
                    );
                    if above {
                        assert!(
                            (4..a.y as usize - 4).contains(&y),
                            "upper card crossed line at {y}"
                        );
                    } else {
                        assert!(
                            (a.bottom() as usize + 4..shot.height as usize - 4).contains(&y),
                            "lower card crossed line at {y}"
                        );
                    }
                }
            }
            assert!(painted);
            let edge = if above { a.y } else { a.bottom() };
            let middle = shot.width as f32 / 2.0;
            for (x, distance) in [(a.x, 2.0), (middle, 2.0), (middle, 18.0)] {
                self.ctx.input.pointer = Some((x, edge + if above { -distance } else { distance }));
                self.frame();
                assert!(
                    self.overlay.app.media.active_hover.is_some(),
                    "lost hover at {distance}"
                );
            }
        }

        fn scroll(&mut self, delta: f32) {
            self.ctx.input.scroll = delta;
            self.frame();
            self.frame();
            assert!(self.overlay.app.media.active_hover.is_some());
        }

        fn click(&mut self, text: &str) -> FrameOutput {
            let r = self.bounds(text);
            let p = ((r.x0 + r.x1) as f32 / 2.0, (r.y0 + r.y1) as f32 / 2.0);
            assert!(!self.overlay.request.anchor.contains(p.0, p.1));
            self.ctx.input.pointer = Some(p);
            self.frame();
            self.ctx.input.down = true;
            self.ctx.input.pressed = true;
            self.frame();
            self.ctx.input.down = false;
            self.ctx.input.released = true;
            self.frame()
        }
    }

    #[test]
    fn crossing_the_gap_is_temporary_but_the_card_itself_stays_interactive() {
        for (y, above) in [(12.0, false), (470.0, true)] {
            let mut s = Scene::new(320.0, 510.0, y, 1.0, MediaHoverFrames::Adjacent(None));
            let start = std::time::Instant::now();
            s.ctx.input.time = Some(start);
            s.show([ready(80, 80, false)]);
            let a = s.overlay.request.anchor;
            let edge = if above { a.y - 2.0 } else { a.bottom() + 2.0 };
            s.ctx.input.pointer = Some((a.x, edge));
            for ms in [10, 80, 120] {
                s.ctx.input.time = Some(start + std::time::Duration::from_millis(ms));
                s.frame();
                assert!(s.overlay.app.media.active_hover.is_some());
            }
            s.ctx.input.time = Some(start + std::time::Duration::from_millis(200));
            s.frame();
            assert!(
                s.overlay.app.media.active_hover.is_none(),
                "stuck in the gap"
            );
            s.ctx.input.pointer = Some((a.x, a.y + 10.0));
            s.ctx.input.time = Some(start + std::time::Duration::from_millis(220));
            s.frame();
            let pin = s.bounds("固定预览");
            s.ctx.input.pointer = Some((
                (pin.x0 + pin.x1) as f32 / 2.0,
                (pin.y0 + pin.y1) as f32 / 2.0,
            ));
            for ms in [250, 500, 1000] {
                s.ctx.input.time = Some(start + std::time::Duration::from_millis(ms));
                s.frame();
                assert!(s.overlay.app.media.active_hover.is_some());
            }
        }
    }

    #[test]
    fn shrinks_only_the_display_before_scrolling_in_either_direction() {
        for (w, h, y, scale, above, width, height) in [
            (320.0, 370.0, 12.0, 1.0, false, 108, 216),
            (194.0, 510.0, 478.0, 1.0, true, 216, 108),
            (360.0, 430.0, 12.0, 1.5, false, 108, 216),
        ] {
            let mut s = Scene::new(w, h, y, scale, MediaHoverFrames::Adjacent(None));
            s.show([ready(width, height, true)]);
            s.enter(above);
            let image = s
                .ctx
                .accessibility()
                .nodes
                .iter()
                .find(|(_, n)| n.role() == accesskit::Role::Image)
                .unwrap()
                .1
                .bounds()
                .unwrap();
            let (iw, ih) = (image.x1 - image.x0, image.y1 - image.y0);
            assert!(iw < f64::from(width) && ih < f64::from(height) && iw.min(ih) >= 24.0);
            assert!((iw / ih - f64::from(width) / f64::from(height)).abs() < 0.01);
            let cache = s.overlay.app.media.hover_cache.as_ref().unwrap();
            assert_eq!(cache.cached_bitmap(0).unwrap().size(), (width, height));
            let pin = s.bounds("固定预览");
            assert!(pin.y1 < f64::from(h) && pin.x1 < f64::from(w));
            s.scroll(900.0);
            assert_eq!(pin, s.bounds("固定预览"), "unnecessary scroll");
            s.click("灰色背景");
            assert!(!s.overlay.app.media.viewer.options.gray);
            s.click("固定预览");
            assert!(s.overlay.app.media.active_hover.is_none());
        }
    }

    #[test]
    fn scrolled_large_text_pager_keeps_its_hit_target_on_a_bad_page() {
        let mut s = Scene::new(
            242.0,
            338.0,
            192.0,
            1.5,
            MediaHoverFrames::UiControl(vec![1, 99, 2]),
        );
        let message = "此帧不可用，检查图片资源。".repeat(12);
        let unavailable = MediaPreview::Unavailable {
            title: "missing".into(),
            reason: message.clone(),
            can_open_in_pvf: None,
        };
        s.show([ready(216, 216, false), unavailable, ready(8, 4, false)]);
        s.enter(true);
        let initial = s.bounds("下一张");
        s.scroll(1000.0);
        let next = s.bounds("下一张");
        assert!(
            next.y0 >= 4.0 && next.y1 < initial.y1 && next.x1 <= 238.0,
            "{initial:?} -> {next:?}"
        );
        let pin = s.bounds("固定预览");
        assert!(pin.y1 < 192.0 && s.bounds("增强半透明").x1 <= 238.0);
        s.click("下一张");
        s.frame();
        s.bounds("2/3");
        assert_eq!(s.bounds("下一张"), next);
        assert_eq!(s.bounds("固定预览"), pin);
        assert!(
            s.ctx
                .accessibility()
                .nodes
                .iter()
                .any(|(_, n)| n.label() == Some("固定预览") && n.is_disabled())
        );
        s.scroll(-1000.0);
        let reason = s.bounds(&message);
        assert!(reason.y0 >= 4.0 && reason.y1 < s.bounds("下一张").y0);
        s.scroll(1000.0);
        assert_eq!(s.bounds("下一张"), next);
        s.click("下一张");
        s.frame();
        s.bounds("3/3");
        assert_eq!(s.bounds("下一张"), next);
        s.click("上一张");
        assert_eq!(s.overlay.app.media.hover_page, 1);
    }

    #[test]
    fn long_missing_pack_hint_scrolls_to_a_working_folder_button() {
        for (width, scale) in [(264.0, 1.5), (184.0, 2.0)] {
            let mut s = Scene::new(width, 222.0, 55.0, scale, MediaHoverFrames::Adjacent(None));
            s.show([MediaPreview::NeedsImagePacks {
                title: "sample.ani".into(),
                hint: "未挂载 ImagePacks2，无法解码。".repeat(8),
                can_open_in_pvf: Some("sample.ani".into()),
            }]);
            s.enter(false);
            let label = "指定 ImagePacks2…";
            let before = s.bounds(label);
            s.scroll(2000.0);
            let after = s.bounds(label);
            assert!(
                after.y0 < before.y0
                    && after.y0 > 75.0
                    && after.y1 <= 218.0
                    && after.x1 <= f64::from(width) - 4.0,
                "{after:?}"
            );
            assert!(
                matches!(s.click(label).file_dialog, Some((_, dialog)) if dialog.kind == cpui::FileDialogKind::OpenFolder)
            );
        }
    }
}

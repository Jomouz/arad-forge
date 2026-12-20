// SPDX-License-Identifier: GPL-3.0-only
//! Pointer dwell for editor cards. The trip to a card is never a click target.

use std::sync::{Arc, Weak};
use std::time::Duration;

use cpui::{Rect, Ui};

use super::input::{InputFrame, ReferenceAction};
use super::{CodeEditor, DiagnosticIndex, HoverTarget};

type Point = (f32, f32);

const CARD_DELAY_MS: u64 = 300;
const MEDIA_DELAY_MS: u64 = 150;
pub(crate) const CROSSING_MS: u64 = 140;

struct Candidate {
    target: HoverTarget,
    anchor: Point,
    ready_at: u64,
    painted: bool,
}

impl Candidate {
    fn same_location(&self, target: &HoverTarget, anchor: Point) -> bool {
        // Media is anchored near the first pointer position, not the token start.
        self.target == *target
            && self.anchor.1 == anchor.1
            && (self.anchor.0 == anchor.0 || matches!(target, HoverTarget::MediaRef { .. }))
    }
}

// Only reuse the last hit (including a miss). The candidate already owns the
// parsed strings and frame list; a stationary frame need not clone them.
struct Probe {
    pointer: Point,
    options: (bool, bool, bool),
    clickable: bool,
}

#[derive(Clone, Copy, PartialEq)]
struct CanvasPosition {
    origin: Point,
    scroll: Point,
    visible_lines: usize,
    layout: Option<(u64, u32, u32, u32, bool)>,
    widths: Option<(u64, u32)>,
}

struct HoverView {
    position: CanvasPosition,
    diagnostics: Weak<DiagnosticIndex>,
}

#[derive(Default)]
pub(super) struct HoverState {
    candidate: Option<Candidate>,
    crossing: Option<(Candidate, u64)>,
    dismissed_at: Option<Point>,
    // Independent of probes: folding clears the live hitbox before input, and
    // both hover options can be off when Ctrl is first pressed.
    last_position: Option<CanvasPosition>,
    view: Option<HoverView>,
    probe: Option<Probe>,
    pub(super) reference_press: Option<(Rect, ReferenceAction)>,
    #[cfg(test)]
    pub(super) probes: usize,
}

impl HoverState {
    pub(super) fn dismiss(&mut self, pointer: Option<Point>) -> bool {
        let changed = self.candidate.is_some() || self.crossing.is_some();
        *self = Self {
            dismissed_at: pointer,
            last_position: self.last_position,
            ..Self::default()
        };
        changed
    }

    pub(super) fn can_start(&mut self, x: f32, y: f32) -> bool {
        if let Some((px, py)) = self.dismissed_at
            && (px - x).abs() <= 2.0
            && (py - y).abs() <= 2.0
        {
            return false;
        }
        self.dismissed_at = None;
        true
    }

    fn active(&self, now: u64) -> Option<&Candidate> {
        if let Some((previous, until)) = &self.crossing
            && now < *until
        {
            return Some(previous);
        }
        self.candidate.as_ref().filter(|item| item.ready_at <= now)
    }

    pub(super) fn enter_card(&mut self, now: u64) {
        if let Some((previous, until)) = self.crossing.take()
            && now < until
        {
            self.candidate = Some(previous);
            self.probe = None;
        }
    }

    // Caret blinks and the crossing timeout can preempt a pending dwell wakeup.
    fn rearm(&mut self, ui: &mut Ui<'_>, now: u64) {
        if let Some((_, until)) = &self.crossing {
            if now < *until {
                ui.request_repaint_after(Duration::from_millis(*until - now));
            } else {
                self.crossing = None;
            }
        }
        if let Some(item) = &self.candidate
            && now < item.ready_at
        {
            ui.request_repaint_after(Duration::from_millis(item.ready_at - now));
        }
    }

    /// Let the pointer reach the buttons across the gap. Meanwhile start timing
    /// the actual text underneath, so stopping on the next row costs no extra delay.
    fn update(
        &mut self,
        ui: &mut Ui<'_>,
        now: u64,
        detected: Option<(HoverTarget, Point)>,
        card: Option<Rect>,
        pointer: Point,
        line_h: f32,
    ) {
        if let Some((previous, _)) = &self.crossing
            && let Some((target, anchor)) = &detected
            && previous.same_location(target, *anchor)
        {
            self.enter_card(now);
            return;
        }
        let (x, y) = pointer;
        let in_gap = card.is_some_and(|rect| {
            self.active(now).is_some_and(|item| {
                let top = item.anchor.1;
                (rect.x..rect.right()).contains(&x)
                    && ((top + line_h..rect.y).contains(&y) || (rect.bottom()..top).contains(&y))
            })
        });
        if !in_gap && self.crossing.take().is_some() {
            ui.request_repaint();
        }
        match (&self.candidate, &detected) {
            (Some(item), Some((target, anchor))) if item.same_location(target, *anchor) => return,
            (None, None) => return,
            _ => {}
        }
        if in_gap && self.crossing.is_none() {
            if let Some(previous) = self.candidate.take() {
                self.crossing = Some((previous, now + CROSSING_MS));
                ui.request_repaint_after(Duration::from_millis(CROSSING_MS));
            }
        } else if self.candidate.is_some() {
            ui.request_repaint();
        }
        self.candidate = detected.map(|(target, anchor)| {
            let delay = if matches!(target, HoverTarget::MediaRef { .. }) {
                MEDIA_DELAY_MS
            } else {
                CARD_DELAY_MS
            };
            ui.request_repaint_after(Duration::from_millis(delay + 1));
            Candidate {
                target,
                anchor,
                ready_at: now + delay,
                painted: false,
            }
        });
    }
}

impl CodeEditor {
    /// Different tags can clamp to the same card rectangle. A button must
    /// belong to the candidate the user actually saw before this frame.
    pub(super) fn stable_hover_card(&mut self, frame: &InputFrame<'_>) -> Option<Rect> {
        let rect = self.hover_hitbox.as_ref()?.card_rect;
        if self.hover_forced.is_none() {
            let owner = match &mut self.hover.crossing {
                Some((previous, until)) if frame.now_ms < *until => previous,
                _ => self.hover.candidate.as_mut()?,
            };
            if !std::mem::replace(&mut owner.painted, true) {
                return None;
            }
        }
        (frame.previous_card == Some(rect)).then_some(rect)
    }

    fn canvas_position(&self) -> CanvasPosition {
        CanvasPosition {
            origin: (self.last_rect.x, self.last_rect.y),
            scroll: (self.scroll_x, self.scroll_y),
            visible_lines: self.visible.len(),
            layout: self.layout_key,
            widths: self.width_context,
        }
    }

    pub(super) fn canvas_moved(&mut self) -> bool {
        let position = self.canvas_position();
        self.hover
            .last_position
            .replace(position)
            .is_some_and(|old| old != position)
    }

    pub(super) fn remember_hover_view(&mut self) {
        self.hover.view = Some(HoverView {
            position: self.canvas_position(),
            // Preserve allocation identity, not the old messages and line index.
            diagnostics: Arc::downgrade(&self.diagnostic_index),
        });
    }

    pub(super) fn hover_view_changed(&self) -> bool {
        self.hover.view.as_ref().is_some_and(|view| {
            view.position != self.canvas_position()
                || view.diagnostics.as_ptr() != Arc::as_ptr(&self.diagnostic_index)
        })
    }

    pub(super) fn update_pointer_hover(
        &mut self,
        ui: &mut Ui<'_>,
        frame: &InputFrame<'_>,
        pointer: Point,
        card: Option<Rect>,
        ctx: &super::EditorCtx<'_>,
    ) -> bool {
        self.hover.rearm(ui, frame.now_ms);
        let options = (
            self.comments_enabled(),
            self.show_media_hover,
            !ctx.current_lst_entries(self.version).is_empty(),
        );
        if let Some(probe) = &self.hover.probe
            && probe.pointer == pointer
            && probe.options == options
        {
            return probe.clickable;
        }
        let (lx, ly) = pointer;
        let detected = self.detect_hover_target(ui, frame.m, lx, ly, frame.diag_map, ctx);
        let clickable = detected.as_ref().is_some_and(|(target, _)| match target {
            HoverTarget::Path { .. } | HoverTarget::SoundRef { .. } => true,
            HoverTarget::MediaRef {
                frames: super::MediaHoverFrames::Records(_),
                ..
            } => true,
            // Frame numbers and plain-text quotes preview but do not jump.
            HoverTarget::MediaRef { line, range, .. } => {
                self.buf.line(*line)[range.clone()].starts_with('`')
            }
            _ => false,
        });
        let detected = detected.filter(|(target, _)| self.hover_enabled(target));
        self.hover
            .update(ui, frame.now_ms, detected, card, pointer, frame.m.line_h);
        self.remember_hover_view();
        self.hover.probe = Some(Probe {
            pointer,
            options,
            clickable,
        });
        clickable
    }

    pub(crate) fn dismiss_hover(&mut self, pointer: Option<Point>) {
        self.hover.dismiss(pointer);
        self.hover.last_position = None;
        self.hover_forced = None;
        self.hover_hitbox = None;
    }

    fn comments_enabled(&self) -> bool {
        self.show_hover_cards && (!self.hover_requires_ctrl || self.hover_ctrl_down)
    }

    fn hover_enabled(&self, target: &HoverTarget) -> bool {
        match target {
            HoverTarget::MediaRef { .. } => self.show_media_hover,
            _ => self.comments_enabled(),
        }
    }

    pub(super) fn active_hover_target(&self, now: u64) -> Option<(&HoverTarget, Point)> {
        if let Some((target, pos)) = &self.hover_forced {
            return Some((target, *pos));
        }
        let current = self.hover.active(now)?;
        (self.completion.is_none()
            && !self.hover_view_changed()
            && self.hover_enabled(&current.target))
        .then_some((&current.target, current.anchor))
    }
}

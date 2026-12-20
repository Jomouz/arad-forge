// SPDX-License-Identifier: GPL-3.0-only
//! Shared IMG/ANI transport. Seeking and late repaints touch timing metadata
//! only; the caller materializes just the resulting frame.
use super::{Duration, IconName, MediaViewerState, Style, Ui};

const SPEEDS: [(u64, &str); 6] = [
    (25, "0.25×"),
    (50, "0.5×"),
    (100, "1×"),
    (150, "1.5×"),
    (200, "2×"),
    (400, "4×"),
];

pub(super) fn frame_ends(delays: impl Iterator<Item = u32>) -> impl Iterator<Item = u64> {
    let mut end = 0;
    delays.map(move |ms| {
        end += u64::from(ms.max(24));
        end
    })
}

#[derive(Default)]
pub(super) struct FrameClock {
    last_ms: Option<u64>,
    // Hundredths of a source millisecond. Never round individual frames or
    // cycles to wall-clock milliseconds; only round the next wake-up.
    remaining: u64,
}

impl FrameClock {
    pub(super) fn running_until(now: u64, deadline: u64) -> Self {
        Self {
            last_ms: Some(now),
            remaining: deadline.saturating_sub(now) * 100,
        }
    }

    pub(super) fn pause(&mut self) {
        self.last_ms = None;
    }

    pub(super) fn tick(
        &mut self,
        now: u64,
        frame: &mut usize,
        ends: &[u64],
        speed: u64,
        looping: bool,
    ) -> Option<Duration> {
        let elapsed = now.saturating_sub(self.last_ms.replace(now).unwrap_or(now));
        let advance = elapsed.saturating_mul(speed);
        let end = ends[*frame];
        if self.remaining == 0 {
            let start = if *frame == 0 { 0 } else { ends[*frame - 1] };
            self.remaining = (end - start) * 100;
        }
        if advance < self.remaining {
            self.remaining -= advance;
        } else {
            let duration = ends[ends.len() - 1] * 100;
            let position = (end * 100).saturating_add(advance - self.remaining);
            if !looping && position >= duration {
                *frame = ends.len() - 1;
                *self = Self::default();
                return None;
            }
            let offset = position % duration;
            *frame = ends.partition_point(|&end| end * 100 <= offset);
            self.remaining = ends[*frame] * 100 - offset;
        }
        Some(Duration::from_millis(self.remaining.div_ceil(speed)))
    }
}

impl MediaViewerState {
    pub(super) fn reset_for_document(
        &mut self,
        revision: (u64, u64),
        auto_play: bool,
        looping: bool,
        delays: impl Iterator<Item = u32>,
    ) {
        if self.document == Some(revision) {
            return;
        }
        self.document = Some(revision);
        self.frame_idx = 0;
        self.palette_idx = 0;
        self.looping = looping;
        self.playing = auto_play;
        self.clock = FrameClock::default();
        self.jump.clear();
        self.selection.clear();
        self.frame_ends.clear();
        self.frame_ends.extend(frame_ends(delays));
        self.invalidate_bitmap();
        self.cached_meta_line.clear();
        self.cached_error = None;
        self.reported_decode_errors.clear();
    }

    fn seek(&mut self, frame: usize) {
        self.playing = false;
        self.clock = FrameClock::default();
        self.frame_idx = frame;
    }

    fn toggle_play(&mut self) {
        if !self.playing
            && self.frame_idx + 1 == self.frame_ends.len()
            && !self.looping
            && self.clock.remaining == 0
        {
            self.frame_idx = 0;
        }
        self.playing = !self.playing;
        self.clock.pause();
    }

    fn tick(&mut self, now: u64) -> Option<Duration> {
        if !self.playing || self.frame_ends.len() <= 1 {
            return None;
        }
        let wait = self.clock.tick(
            now,
            &mut self.frame_idx,
            &self.frame_ends,
            self.speed,
            self.looping,
        );
        self.playing = wait.is_some();
        wait
    }

    pub(super) fn advance_playback(&mut self, ui: &mut Ui<'_>) {
        // Each window has its own elapsed time origin.
        if self.playback_window.replace(ui.window()) != Some(ui.window()) {
            self.clock.pause();
        }
        if let Some(wait) = self.tick(ui.elapsed().as_millis() as u64) {
            ui.request_repaint_after(wait);
        }
    }

    pub(super) fn render_transport(&mut self, ui: &mut Ui<'_>) {
        let total = self.frame_ends.len();
        let i = self.frame_idx;
        let old = (i, self.playing, self.speed);
        ui.container(Style::row().w_fill().items_center().flex_wrap().gap(6))
            .children(|ui| {
                ui.row().items_center().gap(4).children(|ui| {
                    if ui
                        .button("上一帧")
                        .icon(IconName::ChevronLeft)
                        .icon_only()
                        .ghost()
                        .small()
                        .disabled(total <= 1)
                        .tooltip("上一帧")
                        .clicked()
                    {
                        self.seek((i + total - 1) % total);
                    }
                    if total > 1
                        && ui
                            .button(if self.playing { "暂停" } else { "播放" })
                            .icon(if self.playing {
                                IconName::Pause
                            } else {
                                IconName::Play
                            })
                            .outline()
                            .small()
                            .clicked()
                    {
                        self.toggle_play();
                    }
                    if ui
                        .button("下一帧")
                        .icon(IconName::ChevronRight)
                        .icon_only()
                        .ghost()
                        .small()
                        .disabled(total <= 1)
                        .tooltip("下一帧")
                        .clicked()
                    {
                        self.seek((i + 1) % total);
                    }
                    if total > 20 && ui.button("+10").ghost().small().clicked() {
                        self.seek((i + 10).min(total - 1));
                    }
                    ui.text(format!("帧 #{i} / 共 {total} 帧"))
                        .text_sm()
                        .mono()
                        .muted();
                });
                if total > 1 {
                    ui.select(&mut self.speed, &SPEEDS)
                        .w(82)
                        .aria_label("播放倍率");
                    ui.checkbox(&mut self.looping, "循环播放");
                }
            });
        if total > 1 {
            ui.row().items_center().w_fill().gap(6).children(|ui| {
                let mut position = i;
                if ui
                    .slider(&mut position, 0..=total - 1)
                    .step(1)
                    .w_fill()
                    .aria_label("帧时间轴")
                    .changed()
                {
                    self.seek(position);
                }
                let submitted = ui
                    .text_input(&mut self.jump)
                    .small()
                    .w(78)
                    .aria_label("跳转帧号")
                    .placeholder(format!("0–{}", total - 1))
                    .submitted();
                if ui.button("跳帧").small().outline().clicked() || submitted {
                    if let Ok(frame) = self.jump.trim().parse::<usize>()
                        && frame < total
                    {
                        self.seek(frame);
                        self.jump.clear();
                    } else {
                        ui.toast(format!("请输入 0 至 {} 之间的帧号", total - 1));
                    }
                }
            });
        }
        if old != (self.frame_idx, self.playing, self.speed) {
            ui.request_repaint();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_shot_finishes_on_last_frame_and_replays_from_start() {
        let mut v = MediaViewerState::default();
        v.reset_for_document((1, 0), true, false, [50, 75, 125].into_iter());
        assert_eq!(v.tick(10), Some(Duration::from_millis(50)));
        assert_eq!(v.tick(60), Some(Duration::from_millis(75)));
        assert_eq!(v.frame_idx, 1);
        assert_eq!(v.tick(259), Some(Duration::from_millis(1)));
        assert_eq!(v.tick(260), None);
        assert_eq!(v.frame_idx, 2);
        assert!(!v.playing);
        v.toggle_play();
        assert_eq!(v.frame_idx, 0);
        assert_eq!(v.tick(300), Some(Duration::from_millis(50)));
        v.seek(1);
        assert_eq!(v.tick(2000), None);
        assert_eq!(v.frame_idx, 1);
    }

    #[test]
    fn pinned_clock_starts_mid_step_and_catches_up_without_drift() {
        let ends = [30, 80, 150];
        let mut clock = FrameClock::running_until(100, 120);
        let mut frame = 1;
        let wait = clock.tick(150_205, &mut frame, &ends, 100, true);
        assert_eq!((frame, wait), (0, Some(Duration::from_millis(15))));
        clock.pause();
        let wait = clock.tick(200_000, &mut frame, &ends, 100, false);
        assert_eq!(wait, Some(Duration::from_millis(15)));
        assert_eq!(clock.tick(200_135, &mut frame, &ends, 100, false), None);
        assert_eq!(frame, 2);
    }

    #[test]
    fn fractional_cycles_keep_their_phase_over_many_repaints() {
        let mut v = MediaViewerState::default();
        v.reset_for_document((1, 0), true, true, [25, 25].into_iter());
        v.speed = 400;
        for now in [0, 6, 7, 12, 13, 120, 125, 125_006] {
            let source_ms = now * 4 % 50;
            let wait = v.tick(now).unwrap();
            assert_eq!(v.frame_idx, (source_ms / 25) as usize);
            assert_eq!(wait.as_millis() as u64, (25 - source_ms % 25).div_ceil(4));
        }
    }

    #[test]
    fn pause_on_last_step_and_speed_change_preserve_remaining_time() {
        let mut v = MediaViewerState::default();
        v.reset_for_document((1, 0), true, false, [50, 100].into_iter());
        assert_eq!(v.tick(0), Some(Duration::from_millis(50)));
        assert_eq!(v.tick(90), Some(Duration::from_millis(60)));
        v.toggle_play();
        assert_eq!(v.tick(1000), None);
        v.speed = 150;
        v.toggle_play();
        assert_eq!(v.frame_idx, 1);
        assert_eq!(v.tick(1000), Some(Duration::from_millis(40)));
        assert_eq!(v.tick(1020), Some(Duration::from_millis(20)));
        v.speed = 50;
        assert_eq!(v.tick(1020), Some(Duration::from_millis(60)));
        assert_eq!(v.tick(1080), None);
        v.toggle_play();
        assert_eq!(v.frame_idx, 0);
    }

    #[test]
    fn scaled_clock_skips_whole_cycles_without_visiting_intermediate_pixels() {
        let mut v = MediaViewerState::default();
        v.reset_for_document((1, 0), true, true, std::iter::repeat_n(24, 150));
        v.speed = 400;
        assert_eq!(v.tick(0), Some(Duration::from_millis(6)));
        assert_eq!(v.tick(9_894), Some(Duration::from_millis(6)));
        assert_eq!(v.frame_idx, 149);
        assert_eq!(v.tick(9_900), Some(Duration::from_millis(6)));
        assert_eq!(v.frame_idx, 0);
        v.looping = false;
        assert_eq!(v.tick(20_000), None);
        assert_eq!(v.frame_idx, 149);
    }
}

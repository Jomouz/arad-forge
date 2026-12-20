// SPDX-License-Identifier: GPL-3.0-only
use super::{AradForgeApp, FrameClock, MediaPreview, PinnedPreview, Ui, frame_ends};
use crate::core::{
    archive::Source,
    media::{AniData, AniFrame, parse_ani, prepare_ani_frames},
};
use crate::service::media::animation_to_preview;
use std::sync::{Arc, mpsc};

// Bound retained display bitmaps independently of the short hover preview.
const MAX_STEPS: usize = 256;

fn read_animation(source: &Source, path: &str) -> Option<AniData> {
    if source.entry_size(path)? > 1024 * 1024 {
        return None;
    }
    let (raw, text) = crate::service::WorkspaceSession::animation_input(source, path);
    parse_ani(&raw, text.as_deref())
}

pub(super) struct Pending {
    revision: u64,
    receiver: mpsc::Receiver<Result<(String, MediaPreview, Transport), &'static str>>,
    _active: Arc<()>,
}

#[derive(Clone, Copy, Default, PartialEq)]
enum Clip {
    #[default]
    Full,
    Repeat,
    Tail,
}

pub(super) struct Transport {
    original: Vec<u32>,
    split: Option<(usize, usize)>,
    clip: Clip,
    continuous: bool,
    pub(super) start: usize,
}

// Only infer a range from exact, non-static repetitions, never from a
// change in IMG number alone. Preserve the entire timeline as the default.
fn split(frames: &[AniFrame]) -> Option<(usize, usize)> {
    for period in 2..=frames.len() / 2 {
        let prefix = &frames[..period];
        if !frames[period..].starts_with(prefix) || prefix.iter().all(|f| f == &prefix[0]) {
            continue;
        }
        let mut tail = period * 2;
        while frames[tail..].starts_with(prefix) {
            tail += period;
        }
        return (frames.len() - tail >= 2 && !prefix.starts_with(&frames[tail..]))
            .then_some((period, tail));
    }
    None
}

impl Transport {
    fn new(frames: &[AniFrame]) -> Self {
        Self {
            original: frames.iter().take(MAX_STEPS).map(|f| f.delay_ms).collect(),
            split: (frames.len() <= MAX_STEPS).then(|| split(frames)).flatten(),
            clip: Clip::Full,
            continuous: true,
            start: 0,
        }
    }

    fn timeline(&mut self) -> Vec<u64> {
        let range = match (self.clip, self.split) {
            (Clip::Repeat, Some((period, _))) => 0..period,
            (Clip::Tail, Some((_, tail))) => tail..self.original.len(),
            _ => 0..self.original.len(),
        };
        self.start = range.start;
        frame_ends(
            self.original[range]
                .iter()
                .map(|&ms| if self.continuous { ms.min(200) } else { ms }),
        )
        .collect()
    }

    pub(super) fn controls(&mut self, ui: &mut Ui<'_>) -> bool {
        let before = (self.clip, self.continuous);
        if self.split.is_some() {
            ui.row().w_fill().justify_center().children(|ui| {
                ui.segmented(&mut self.clip).small().children(|g| {
                    g.item(Clip::Full, "完整");
                    g.item(Clip::Repeat, "重复段");
                    g.item(Clip::Tail, "尾段");
                });
            });
        }
        ui.row().w_fill().justify_center().children(|ui| {
            ui.segmented(&mut self.continuous).small().children(|g| {
                g.item(true, "连续播放");
                g.item(false, "原始节奏");
            });
        });
        before != (self.clip, self.continuous)
    }
}

impl PinnedPreview {
    pub(super) fn restart_catalog(&mut self) {
        let Some(transport) = &mut self.transport else {
            return;
        };
        self.frames.ends = transport.timeline();
        self.frames.looping = true;
        self.index = 0;
        self.clock = FrameClock::default();
        self.playing = self.frames.ends.len() > 1;
    }
}

impl AradForgeApp {
    pub(crate) fn play_catalog_ani(&mut self, ui: &mut Ui<'_>, path: String) {
        let Some(packs) = self.session.media.packs().cloned() else {
            ui.toast("请先挂载 ImagePacks2");
            return;
        };
        let Some(source) = self.session.source.clone() else {
            return;
        };
        let (tx, receiver) = mpsc::channel();
        let waker = ui.waker();
        let active = Arc::new(());
        let weak = Arc::downgrade(&active);
        self.media.pinned.pending = Some(Pending {
            revision: self.session.media.pin_revision(),
            receiver,
            _active: active,
        });
        rayon::spawn(move || {
            if weak.strong_count() == 0 {
                return;
            }
            let result = (|| {
                let ani = {
                    let guard = source.read().unwrap_or_else(|e| e.into_inner());
                    read_animation(&guard, &path).ok_or("动画不可读或过大")?
                };
                if weak.strong_count() == 0 {
                    return Err("已取消");
                }
                let mut rendered =
                    prepare_ani_frames(&ani, &packs, MAX_STEPS).ok_or("未找到可解码的动画贴图")?;
                rendered.is_loop = true;
                let transport = Transport::new(&ani.frames);
                let mut preview = animation_to_preview(path.clone(), rendered, Some(path.clone()));
                if transport.split.is_some()
                    && let MediaPreview::Ready { subtitle, .. } = &mut preview
                {
                    *subtitle = format!("{} 帧 · 循环 · 2 个推断片段", ani.frames.len());
                }
                Ok((path, preview, transport))
            })();
            if tx.send(result).is_ok() {
                waker.wake();
            }
        });
    }

    pub(super) fn poll_catalog(&mut self, ui: &mut Ui<'_>) {
        let revision = self.session.media.pin_revision();
        let Some(job) = &self.media.pinned.pending else {
            return;
        };
        if job.revision != revision || !self.game_data.open {
            self.media.pinned.pending = None;
            return;
        }
        let result = match job.receiver.try_recv() {
            Err(mpsc::TryRecvError::Empty) => return,
            Err(mpsc::TryRecvError::Disconnected) => Err("动画加载失败"),
            Ok(value) => value,
        };
        self.media.pinned.pending = None;
        match result {
            Ok((path, preview, transport)) => {
                self.open_catalog(ui, path, Arc::new(preview), transport)
            }
            Err(message) => {
                ui.toast(message);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires a local client directory list in NPC_CLIENTS"]
    fn real_catalog_coverage() {
        use crate::core::{
            archive::Source,
            game_data::{GameIndex, Visual},
            media::ImagePackLibrary,
            text::EncodingChoice,
        };
        for (i, root) in
            std::env::split_paths(&std::env::var_os("NPC_CLIENTS").unwrap()).enumerate()
        {
            let source = Source::open(&root.join("Script.pvf"), EncodingChoice::Auto).unwrap();
            let packs = Arc::new(ImagePackLibrary::open(&root.join("ImagePacks2")).unwrap());
            let index = GameIndex::build(&source);
            let (
                mut refs,
                mut playable,
                mut steps,
                mut blank,
                mut split_count,
                mut long,
                mut multi,
                mut missing,
            ) = (0, 0, 0, 0, 0, 0, 0, 0);
            for &id in index.npcs.keys() {
                let visual = Visual::npc(&source, &index, id);
                let mut count = 0;
                for row in visual.rows.iter().filter(|row| {
                    row.id.is_none() && row.detail.trim().to_ascii_lowercase().ends_with(".ani")
                }) {
                    count += 1;
                    refs += 1;
                    let Some(ani) = row.path.as_deref().and_then(|p| read_animation(&source, p))
                    else {
                        eprintln!("{i} {id} missing {} path={:?}", row.detail, row.path);
                        missing += 1;
                        continue;
                    };
                    let Some(plan) = prepare_ani_frames(&ani, &packs, MAX_STEPS) else {
                        eprintln!(
                            "{i} {id} unresolved {} indexed={:?}",
                            row.detail,
                            ani.frames.first().map(|f| packs.search_img_paths(
                                f.image_path.rsplit(['/', '\\']).next().unwrap(),
                                2
                            ))
                        );
                        continue;
                    };
                    let visible = plan
                        .frames
                        .iter()
                        .filter(|frame| {
                            frame
                                .rgba
                                .acquire()
                                .as_chunks::<4>()
                                .0
                                .iter()
                                .any(|p| p[3] != 0)
                        })
                        .count();
                    if visible != plan.frames.len() {
                        eprintln!(
                            "{i} {id} visible {visible}/{} {}",
                            plan.frames.len(),
                            row.detail
                        );
                    }
                    playable += usize::from(visible > 0);
                    steps += plan.frames.len();
                    blank += plan.frames.len() - visible;
                    split_count += usize::from(Transport::new(&ani.frames).split.is_some());
                    long += usize::from(ani.frames.len() > MAX_STEPS);
                }
                multi += usize::from(count > 1);
            }
            eprintln!(
                "RESULT {i} packs={} npcs={} refs={refs} playable={playable} steps={steps} blank={blank} split={split_count} long={long} multi={multi} missing={missing}",
                packs.npk_count(),
                index.npcs.len()
            );
            assert!(playable > 0);
        }
    }

    #[test]
    fn repeated_idle_and_tail_have_independent_loop_clocks() {
        let frames: Vec<_> = (0..4)
            .cycle()
            .take(24)
            .chain(4..10)
            .map(|frame_index| AniFrame {
                frame_index,
                delay_ms: if frame_index == 0 { 2380 } else { 180 },
                ..Default::default()
            })
            .collect();
        let mut t = Transport::new(&frames);
        assert_eq!(t.split, Some((4, 24)));
        assert_eq!(t.timeline()[0], 200);
        t.continuous = false;
        t.clip = Clip::Repeat;
        assert_eq!(t.timeline(), [2380, 2560, 2740, 2920]);
        t.clip = Clip::Tail;
        let ends = t.timeline();
        assert_eq!(t.start, 24);
        assert_eq!(ends.len(), 6);
        let mut clock = FrameClock::default();
        let mut index = 0;
        for (now, expected) in [(0, 0), (1079, 5), (1080, 0), (3420, 1)] {
            clock.tick(now, &mut index, &ends, 100, true);
            assert_eq!(index, expected);
        }
        assert_eq!(split(&frames[..24]), None);
        assert_eq!(split(&frames[..23]), None);
        assert_eq!(split(&frames[24..]), None);
    }
}

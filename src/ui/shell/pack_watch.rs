// SPDX-License-Identifier: GPL-3.0-only
//! Poll directory metadata off the UI thread. One generation per worker;
//! dropping the watch interrupts its idle wait and discards late results.

use std::sync::{Arc, Weak, mpsc};
use std::time::Duration;

use super::AradForgeApp;
use crate::core::media::{
    AniData, FramePixels, ImagePackLibrary, RenderedAnimation, prepare_ani_frames,
};
use crate::service::{WorkspaceSession, media::MAX_VIEWER_ANI_FRAMES};

struct PendingLayout {
    revision: u64,
    result: mpsc::Receiver<Option<RenderedAnimation<FramePixels>>>,
}

pub(super) struct PackWatch {
    origin: Weak<ImagePackLibrary>,
    _stop: mpsc::Sender<()>,
    ready: mpsc::Receiver<ImagePackLibrary>,
    layout: Option<PendingLayout>,
}

impl PackWatch {
    fn start(
        session: &WorkspaceSession,
        refresh: bool,
        interval: Duration,
        waker: cpui::Waker,
    ) -> Option<Self> {
        let (stop, stopped) = mpsc::channel();
        let (send, ready) = mpsc::channel();
        let origin = Arc::downgrade(session.media.packs()?);
        let source = origin.clone();
        // Rebuilding a selected ANI can require a full pack scan plus edge
        // decompression. Reuse this single worker and copy only the viewer prefix.
        let (layout, prepare) = if refresh && let Some(ani) = &session.selected_ani {
            let (tx, result) = mpsc::channel();
            let total = ani.frames.len();
            let prefix = AniData {
                is_binary: ani.is_binary,
                is_loop: ani.is_loop,
                frames: ani.frames[..total.min(MAX_VIEWER_ANI_FRAMES)].to_vec(),
            };
            (
                Some(PendingLayout {
                    revision: session.media_revision,
                    result,
                }),
                Some((tx, prefix, total)),
            )
        } else {
            (None, None)
        };
        std::thread::Builder::new()
            .name("pack-watch".into())
            .spawn(move || {
                if let Some((tx, ani, total)) = prepare
                    && let Some(packs) = source.upgrade()
                {
                    let mut layout = prepare_ani_frames(&ani, &packs, MAX_VIEWER_ANI_FRAMES);
                    if let Some(plan) = &mut layout {
                        plan.total_declared_frames = total;
                    }
                    if tx.send(layout).is_ok() {
                        waker.wake();
                    }
                }
                while let Err(mpsc::RecvTimeoutError::Timeout) = stopped.recv_timeout(interval) {
                    let Some(packs) = source.upgrade() else {
                        break;
                    };
                    if let Ok(Some(next)) = packs.changed_generation() {
                        if send.send(next).is_ok() {
                            waker.wake();
                        }
                        break;
                    }
                }
            })
            .ok()?;
        Some(Self {
            origin,
            _stop: stop,
            ready,
            layout,
        })
    }

    fn poll_layout(&mut self, session: &mut WorkspaceSession) {
        let Some(pending) = &self.layout else { return };
        if session.media_revision == pending.revision
            && session.media.packs().is_some_and(|p| self.matches(p))
        {
            match pending.result.try_recv() {
                Ok(layout) => session.selected_ani_rendered = layout,
                Err(mpsc::TryRecvError::Empty) => return,
                Err(mpsc::TryRecvError::Disconnected) => (),
            }
        }
        self.layout = None;
    }

    fn matches(&self, packs: &Arc<ImagePackLibrary>) -> bool {
        self.origin.as_ptr() == Arc::as_ptr(packs)
    }
}

impl AradForgeApp {
    pub(crate) fn refreshing_ani(&self) -> bool {
        self.media.pack_watch.as_ref().is_some_and(|watch| {
            watch
                .layout
                .as_ref()
                .is_some_and(|p| p.revision == self.session.media_revision)
                && self.session.media.packs().is_some_and(|p| watch.matches(p))
        })
    }

    pub(super) fn poll_image_packs(&mut self, ui: &mut cpui::Ui<'_>) {
        let watch = &mut self.media.pack_watch;
        let Some(packs) = self.session.media.packs() else {
            *watch = None;
            return;
        };
        let mut refresh = false;
        if let Some(current) = watch.as_mut().filter(|w| w.matches(packs)) {
            current.poll_layout(&mut self.session);
            match current.ready.try_recv() {
                Ok(next) => {
                    self.session.install_pack_update(next);
                    refresh = true;
                    self.media.hover_cache = None;
                    self.media.viewer.invalidate_bitmap();
                    self.game_data.invalidate_icon();
                    // Pinned previews are independent comparison snapshots.
                    // RowIcons::prepare sees a new Arc and cancels the old batch.
                }
                Err(mpsc::TryRecvError::Empty) => return,
                Err(mpsc::TryRecvError::Disconnected) => (),
            }
        }
        *watch = PackWatch::start(&self.session, refresh, Duration::from_secs(2), ui.waker());
        // Thread creation can fail; never strand the viewer in a loading state.
        if refresh
            && watch.is_none()
            && let Some(ani) = &self.session.selected_ani
        {
            self.session.selected_ani_rendered = self.session.media.render_ani_for_viewer(ani);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn background_layout_matches_viewer_and_rejects_another_document_or_mount() {
        use crate::core::archive::npk::encrypt_npk_name;
        use crate::core::media::AniFrame;
        let dir = tempfile::tempdir().unwrap();
        let path = "sprite/item/preview.img";
        let mut pack = b"NeoplePack_Bill\0".to_vec();
        pack.extend([1, 284, 72].into_iter().flat_map(i32::to_le_bytes));
        pack.extend(encrypt_npk_name(path));
        pack.extend(b"Neople Img File\0");
        pack.extend(
            [36, 0, 2, 1, 0x10, 5, 1, 1, 4, 0, 0, 1, 1]
                .into_iter()
                .flat_map(i32::to_le_bytes),
        );
        pack.extend([3, 2, 1, 255]);
        fs::write(dir.path().join("sprite_item.npk"), pack).unwrap();
        let mut session = WorkspaceSession::new_ephemeral();
        session.mount_image_packs(dir.path()).unwrap();
        session.selected_ani = Some(AniData {
            is_binary: true,
            is_loop: true,
            frames: vec![
                AniFrame {
                    image_path: path.into(),
                    ..Default::default()
                };
                120
            ],
        });
        let prepare = |session: &WorkspaceSession| {
            let (send, wake) = mpsc::channel();
            let watch = PackWatch::start(
                session,
                true,
                Duration::from_secs(5),
                cpui::Waker::new(move || {
                    let _ = send.send(());
                }),
            )
            .unwrap();
            wake.recv_timeout(Duration::from_secs(5)).unwrap();
            watch
        };
        let mut watch = prepare(&session);
        session.media_revision += 1;
        watch.poll_layout(&mut session);
        assert!(session.selected_ani_rendered.is_none() && watch.layout.is_none());
        let mut watch = prepare(&session);
        session.install_pack_update(ImagePackLibrary::open(dir.path()).unwrap());
        watch.poll_layout(&mut session);
        assert!(session.selected_ani_rendered.is_none() && watch.layout.is_none());
        let mut watch = prepare(&session);
        watch.poll_layout(&mut session);
        // A pack refresh must not truncate an animation that the foreground
        // viewer can seek through. Exercise the final step, beyond the old cap.
        let viewer = session
            .media
            .render_ani_for_viewer(session.selected_ani.as_ref().unwrap())
            .unwrap();
        let plan = session.selected_ani_rendered.unwrap();
        assert_eq!(plan.frames.len(), viewer.frames.len());
        assert_eq!((plan.frames.len(), plan.total_declared_frames), (120, 120));
        assert_eq!(&**plan.frames[119].rgba.acquire(), &[1, 2, 3, 255]);
    }

    #[test]
    fn watcher_wakes_for_addition_and_rejects_old_mount_even_at_same_root() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("one.npk"), []).unwrap();
        let mut session = WorkspaceSession::new_ephemeral();
        session.mount_image_packs(dir.path()).unwrap();
        let before = session.media.preview_revision();
        let (send, wake) = mpsc::channel();
        let watch = PackWatch::start(
            &session,
            false,
            Duration::from_millis(10),
            cpui::Waker::new(move || {
                let _ = send.send(());
            }),
        )
        .unwrap();
        fs::write(dir.path().join("two.npk"), []).unwrap();
        wake.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(watch.matches(session.media.packs().unwrap()));
        session.install_pack_update(watch.ready.try_recv().unwrap());
        assert_ne!(before, session.media.preview_revision());
        assert_eq!(session.media.packs().unwrap().npk_count(), 2);
        assert!(!watch.matches(session.media.packs().unwrap()));
    }
}

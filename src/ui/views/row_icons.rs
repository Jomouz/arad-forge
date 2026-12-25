// SPDX-License-Identifier: GPL-3.0-only
use std::{
    collections::{HashMap, VecDeque},
    sync::{
        Arc, OnceLock, RwLock, TryLockError, Weak,
        atomic::{AtomicUsize, Ordering},
        mpsc::{self, Receiver, TryRecvError},
    },
};

use cpui::{Bitmap, IconName, Ui};

use super::thumbnail::scaled_thumbnail;
use crate::{
    core::{
        archive::Source,
        catalog::dict::{MAX_PLAIN_TEXT_BYTES, is_plain_script_ext},
        game_data::{GameIndex, Icon, read_item_tree_fields, read_script_tree_fields},
        media::ImagePackLibrary,
    },
    service::{StepMutation, WorkspaceSession},
};

pub(super) const ICON_EDGE: u32 = 18;
const CACHE_LIMIT: usize = 512;
const LOAD_BATCH: usize = 16;
const _: () = assert!(LOAD_BATCH < usize::BITS as usize);

#[derive(Default)]
struct Thumbnails {
    frames: HashMap<Icon, Option<Bitmap>>,
    order: VecDeque<Icon>,
}

impl Thumbnails {
    fn get(
        &mut self,
        packs: &ImagePackLibrary,
        mut icon: Icon,
        active: impl Fn() -> bool + Sync,
    ) -> Option<Bitmap> {
        icon.path = crate::core::archive::npk::normalize_img_path(&icon.path)?;
        if let Some(bitmap) = self.frames.get(&icon) {
            return bitmap.clone();
        }
        active().then_some(())?;
        let image = icon.decode_while(packs, Some(&active));
        active().then_some(())?;
        // Keep enough pixels for HiDPI without retaining full decoded frames.
        let bitmap = image.and_then(|image| scaled_thumbnail(image, ICON_EDGE * 3, &active));
        active().then_some(())?;
        if self.frames.len() == CACHE_LIMIT
            && let Some(old) = self.order.pop_front()
        {
            self.frames.remove(&old);
        }
        self.order.push_back(icon.clone());
        self.frames.insert(icon, bitmap.clone());
        bitmap
    }
}

#[derive(Default)]
pub(super) struct FilePreview {
    pub grade: Option<&'static str>,
    pub name: Option<String>,
    pub description: Option<String>,
    pub bitmap: Option<Bitmap>,
    pub rarity: Option<i32>,
    pub code: Option<i32>,
}

impl FilePreview {
    fn read(
        source: &RwLock<Source>,
        packs: Option<&ImagePackLibrary>,
        thumbnails: &mut Thumbnails,
        ids: &OnceLock<HashMap<String, i32>>,
        path: &str,
        active: impl Fn() -> bool + Sync,
    ) -> Option<Self> {
        active().then_some(())?;
        let mut code = None;
        let mut description = None;
        let (name, icon, rarity) = {
            // Never park a pool worker behind archive indexing or editing. A busy
            // source is retried on a later frame, not cached as a missing icon.
            let source = match source.try_read() {
                Ok(source) => source,
                Err(TryLockError::WouldBlock) => return None,
                Err(TryLockError::Poisoned(error)) => error.into_inner(),
            };
            if path.ends_with(".qst") {
                use crate::core::game_data::{QuestSummary, grade_label};
                let info = QuestSummary::load(&source, path);
                let code = ids
                    .get_or_init(|| {
                        GameIndex::listed_quests(&source)
                            .into_iter()
                            .filter_map(|e| Some((e.path, e.id?)))
                            .collect()
                    })
                    .get(path)
                    .copied();
                return Some(Self {
                    code,
                    grade: info.as_ref().map(|q| grade_label(q.grade)),
                    name: info.map(|q| q.name),
                    ..Self::default()
                });
            }
            if has_item_rarity(path) {
                code = match &*source {
                    Source::Classic(pack) => pack
                        .get_file(path)
                        .map(|file| pack.list_table.get_code(file))
                        .filter(|&id| id >= 0),
                    _ => ids
                        .get_or_init(|| {
                            let mut by_path = HashMap::new();
                            for entry in GameIndex::listed_items(&source, |_| true) {
                                if let Some(id) = entry.id {
                                    by_path.entry(entry.path).or_insert(id);
                                }
                            }
                            by_path
                        })
                        .get(path)
                        .copied(),
                };
                // Keep rarity-only previews bounded. Mounted packs retain the existing icon path.
                if packs.is_none()
                    && !source
                        .entry_size(path)
                        .is_some_and(|size| (1..=MAX_PLAIN_TEXT_BYTES).contains(&size))
                {
                    return Some(Self {
                        code,
                        ..Self::default()
                    });
                }
                let (rarity, icon, name) = read_item_tree_fields(&source, path, packs.is_some());
                (name, icon, rarity)
            } else {
                // Reuse one read for title fallback, icon and description. Do not
                // parse arbitrarily large scripts just because a folder is visible.
                if !source
                    .entry_size(path)
                    .is_some_and(|size| (1..=MAX_PLAIN_TEXT_BYTES).contains(&size))
                {
                    return Some(Self::default());
                }
                let raw = source.read_file(path);
                active().then_some(())?;
                let fields = read_script_tree_fields(&source, path, &raw, packs.is_some());
                description = fields.description;
                (fields.title, fields.icon, None)
            }
        };
        active().then_some(())?;
        let bitmap = packs
            .zip(icon)
            .and_then(|(packs, icon)| thumbnails.get(packs, icon, &active));
        active().then_some(Self {
            grade: None,
            description,
            name,
            bitmap,
            rarity,
            code,
        })
    }
}

fn has_item_rarity(path: &str) -> bool {
    path.ends_with(".equ") || path.ends_with(".stk")
}

type PreviewBatch = (Vec<(usize, FilePreview)>, Thumbnails);

struct PendingPreviews {
    results: Receiver<PreviewBatch>,
    paths: Arc<[String]>,
    // One bit per row. Bits can only disappear: revisiting a cancelled row
    // requires a fresh read, even if its old result was already sent.
    live: Arc<AtomicUsize>,
    restore_thumbnails: bool,
}

impl PendingPreviews {
    fn retain_visible(&self, visible: &[String]) {
        let mut mask = 0;
        for (index, path) in self.paths.iter().enumerate() {
            if visible.contains(path) {
                mask |= 1 << index;
            }
        }
        self.live.fetch_and(mask, Ordering::Relaxed);
    }
}

impl Drop for PendingPreviews {
    fn drop(&mut self) {
        self.live.store(0, Ordering::Relaxed);
    }
}

#[derive(Default)]
pub(crate) struct RowIcons {
    source: Weak<RwLock<Source>>,
    packs: Option<Weak<ImagePackLibrary>>,
    revision: u64,
    cursor: usize,
    encoding: String,
    pending: Option<PendingPreviews>,
    visible: Vec<String>,
    rows: HashMap<String, FilePreview>,
    insertion_order: VecDeque<String>,
    thumbnails: Thumbnails,
    item_ids: Arc<OnceLock<HashMap<String, i32>>>,
    quest_ids: Arc<OnceLock<HashMap<String, i32>>>,
}

impl RowIcons {
    pub(crate) fn prepare(&mut self, session: &WorkspaceSession) {
        self.visible.clear();
        let Some(shared_source) = &session.source else {
            self.invalidate_pending();
            self.poll();
            *self = Self {
                pending: self.pending.take(),
                ..Self::default()
            };
            return;
        };
        let source = Arc::downgrade(shared_source);
        let packs = session.media.packs().map(Arc::downgrade);
        let packs_match = match (&self.packs, &packs) {
            (None, None) => true,
            (Some(a), Some(b)) => a.ptr_eq(b),
            _ => false,
        };
        let source_changed =
            !self.source.ptr_eq(&source) || self.encoding != session.detected_encoding_label;
        let history = &session.history;
        let revision = history.revision();
        let cursor = history.cursor;
        let mut all_rows_changed = source_changed;
        let mut row_changed = None;
        if !source_changed && self.revision != revision {
            // Only retain the cache when the one intervening history step is known.
            let step = (revision == self.revision.wrapping_add(1)
                && cursor.abs_diff(self.cursor) == 1)
                .then(|| history.steps.get(cursor.max(self.cursor) - 1))
                .flatten();
            match step {
                Some(step) => match step.mutation() {
                    StepMutation::Annotations { .. } => {}
                    StepMutation::FileBytes {
                        before: Some(_),
                        after: Some(_),
                    } if shared_source.try_read().is_ok_and(|source| {
                        // Legacy edits may have already discarded the string link index.
                        matches!(&*source, Source::Classic(_))
                            && step.path != "stringtable.bin"
                            && !crate::core::archive::classic::tables::is_lst_file_path(&step.path)
                            && !source.affects_script_names(&step.path)
                    }) =>
                    {
                        if is_plain_script_ext(&step.path) {
                            row_changed = Some(step.path.as_str());
                        }
                    }
                    _ => all_rows_changed = true,
                },
                None => all_rows_changed = true,
            }
        }
        self.revision = revision;
        self.cursor = cursor;
        if !packs_match {
            self.thumbnails = Thumbnails::default();
        }
        if all_rows_changed {
            self.item_ids = Arc::default();
            self.quest_ids = Arc::default();
        }
        if all_rows_changed || !packs_match {
            self.source = source;
            self.packs = packs;
            self.encoding.clone_from(&session.detected_encoding_label);
            self.invalidate_pending();
            self.rows.clear();
            self.insertion_order.clear();
        } else if let Some(path) = row_changed {
            if self.rows.remove(path).is_some() {
                self.insertion_order.retain(|cached| cached != path);
            }
            self.invalidate_pending();
        }

        self.poll();
    }

    fn invalidate_pending(&mut self) {
        if let Some(pending) = &mut self.pending {
            pending.live.store(0, Ordering::Relaxed);
            pending.restore_thumbnails = false;
        }
    }

    fn poll(&mut self) {
        let Some(pending) = &self.pending else { return };
        match pending.results.try_recv() {
            Ok((batch, thumbnails)) => {
                let mask = pending.live.load(Ordering::Relaxed);
                let rows = batch
                    .into_iter()
                    .filter_map(|(index, row)| {
                        (mask & (1 << index) != 0).then(|| (pending.paths[index].clone(), row))
                    })
                    .collect();
                if pending.restore_thumbnails {
                    self.thumbnails = thumbnails;
                }
                self.store_batch(rows);
            }
            Err(TryRecvError::Disconnected) => {}
            Err(TryRecvError::Empty) => return,
        }
        self.pending = None;
    }

    fn store_batch(&mut self, batch: Vec<(String, FilePreview)>) {
        for (path, preview) in batch {
            if !self.rows.contains_key(&path) {
                self.insertion_order.push_back(path.clone());
            }
            self.rows.insert(path, preview);
        }
        while self.rows.len() > CACHE_LIMIT {
            let path = self
                .insertion_order
                .pop_front()
                .expect("cached rows have an insertion order");
            self.rows.remove(&path);
        }
    }

    pub(super) fn get(&self, path: &str) -> Option<&FilePreview> {
        self.rows.get(path)
    }

    pub(super) fn queue_visible(&self, paths: &mut Vec<String>, path: &str) {
        if path.ends_with(".skl") || self.packs.is_some() && is_plain_script_ext(path) {
            self.queue(paths, path);
        }
    }

    pub(super) fn queue_tree_visible(&self, paths: &mut Vec<String>, path: &str) {
        if has_item_rarity(path)
            || path.ends_with(".qst")
            || path.ends_with(".map")
            || path.ends_with(".mob")
        {
            self.queue(paths, path);
        } else {
            self.queue_visible(paths, path);
        }
    }

    // Directory titles also need script previews without mounted image packs.
    pub(super) fn queue(&self, paths: &mut Vec<String>, path: &str) {
        // While occupied, only intersect the old batch with the whole viewport.
        // New misses must not crowd still-visible work out of the first 16 slots.
        // Once poll frees the slot, the panels collect new misses from scratch.
        if paths.len() < LOAD_BATCH
            && !self.rows.contains_key(path)
            && self
                .pending
                .as_ref()
                .is_none_or(|pending| pending.paths.iter().any(|queued| queued == path))
            && !paths.iter().any(|queued| queued == path)
        {
            paths.push(path.to_owned());
        }
    }

    // Panels only contribute demand. An empty list must not cancel another
    // panel's work; a frame with no contributing panels should cancel it.
    pub(super) fn collect_visible(&mut self, paths: Vec<String>) {
        for path in paths {
            if self.visible.len() == LOAD_BATCH {
                break;
            }
            if !self.visible.contains(&path) {
                self.visible.push(path);
            }
        }
    }

    pub(crate) fn finish_frame(&mut self, ui: &mut Ui<'_>) {
        if self.pending.is_none() && self.visible.is_empty() {
            return;
        }
        let waker = ui.waker();
        self.schedule(move || waker.wake());
        if self.pending.is_some() {
            // Fallback for a busy source, a disconnected worker or a lost wake.
            ui.request_repaint_after(std::time::Duration::from_millis(50));
        }
    }

    fn schedule(&mut self, wake: impl FnOnce() + Send + 'static) {
        if let Some(pending) = &self.pending {
            pending.retain_visible(&self.visible);
            return;
        }
        if self.visible.is_empty() {
            return;
        }
        let Some(source) = self.source.upgrade() else {
            return;
        };
        let packs = self.packs.as_ref().and_then(Weak::upgrade);
        let paths: Arc<[String]> = std::mem::take(&mut self.visible).into();
        let live = Arc::new(AtomicUsize::new((1 << paths.len()) - 1));
        let (tx, results) = mpsc::channel();
        self.pending = Some(PendingPreviews {
            paths: paths.clone(),
            live: live.clone(),
            results,
            restore_thumbnails: true,
        });
        let mut thumbnails = std::mem::take(&mut self.thumbnails);
        let item_ids = self.item_ids.clone();
        let quest_ids = self.quest_ids.clone();
        rayon::spawn(move || {
            let mut rows = Vec::with_capacity(paths.len());
            let mut busy = false;
            for (index, path) in paths.iter().enumerate() {
                let active = || live.load(Ordering::Relaxed) & (1 << index) != 0;
                let row = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    FilePreview::read(
                        &source,
                        packs.as_deref(),
                        &mut thumbnails,
                        if path.ends_with(".qst") {
                            &quest_ids
                        } else {
                            &item_ids
                        },
                        path,
                        active,
                    )
                }))
                .unwrap_or_else(|_| Some(FilePreview::default()));
                if let Some(row) = row {
                    rows.push((index, row));
                } else if active() {
                    busy = true;
                    break;
                }
            }
            if tx.send((rows, thumbnails)).is_ok() && !busy {
                wake();
            }
        });
    }
}

pub(super) fn render_icon(ui: &mut Ui<'_>, bitmap: Option<&Bitmap>, file: &str) {
    let edge = ICON_EDGE as f32;
    ui.row()
        .w(edge)
        .h(edge)
        .min_w(edge)
        .justify_center()
        .items_center()
        .children(|ui| {
            if let Some(bitmap) = bitmap {
                let (w, h) = bitmap.size();
                let scale = edge / w.max(h) as f32;
                ui.image(bitmap)
                    .size(w as f32 * scale, h as f32 * scale)
                    .alt(format_args!(
                        "{}图标 · {file}",
                        if file.ends_with(".skl") {
                            "技能"
                        } else if file.ends_with(".equ") || file.ends_with(".stk") {
                            "物品"
                        } else {
                            "文件"
                        },
                    ));
            } else {
                let icon = match file.rsplit_once('.').map(|(_, ext)| ext) {
                    Some("lst") => IconName::List,
                    Some("str" | "txt") => IconName::FileText,
                    Some("tbl") => IconName::Table,
                    _ => IconName::File,
                };
                let color = ui.theme().muted_foreground;
                ui.icon(icon).size(15).text_color(color);
            }
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_tree_rows_queue_item_previews_without_image_packs() {
        let icons = RowIcons::default();
        let mut paths = Vec::new();
        for path in ["equipment/test.equ", "stackable/test.stk"] {
            icons.queue_visible(&mut paths, path);
        }
        assert!(paths.is_empty());

        for path in [
            "equipment/test.equ",
            "stackable/test.stk",
            "equipment/test.equ",
        ] {
            icons.queue_tree_visible(&mut paths, path);
        }
        assert_eq!(paths, ["equipment/test.equ", "stackable/test.stk"]);
        icons.queue_tree_visible(&mut paths, "map/test.map");
        assert_eq!(paths.last().map(String::as_str), Some("map/test.map"));
        icons.queue_visible(&mut paths, "skill/test.skl");
        assert_eq!(paths.last().map(String::as_str), Some("skill/test.skl"));
    }

    #[test]
    fn rarity_only_previews_read_localized_tags_and_skip_oversized_scripts() {
        use crate::core::{
            archive::{classic::ClassicPack, crypto::CLASSIC_XOR_KEY},
            text::TextEncoding,
        };

        let mut oversized = vec![b' '; MAX_PLAIN_TEXT_BYTES + 1];
        oversized[..11].copy_from_slice(b"[rarity]\n4\n");
        let source = RwLock::new(Source::Classic(ClassicPack::from_memory_files(
            b"row-item-rarity".to_vec(),
            1,
            CLASSIC_XOR_KEY,
            TextEncoding::UTF8,
            &[
                (
                    "equipment/test.equ",
                    "[레어리티]\n3\n[아이콘]\n`test.img`\n0\n".as_bytes(),
                ),
                ("equipment/oversized.equ", &oversized),
            ],
        )));
        let mut thumbnails = Thumbnails::default();
        let normal = FilePreview::read(
            &source,
            None,
            &mut thumbnails,
            &OnceLock::new(),
            "equipment/test.equ",
            || true,
        )
        .unwrap();
        assert_eq!(normal.rarity, Some(3));
        assert!(normal.bitmap.is_none());
        let large = FilePreview::read(
            &source,
            None,
            &mut thumbnails,
            &OnceLock::new(),
            "equipment/oversized.equ",
            || true,
        )
        .unwrap();
        assert_eq!(large.rarity, None);
    }

    #[test]
    fn skill_previews_bound_unicode_text_after_expanding_line_breaks() {
        use crate::core::{
            archive::{classic::ClassicPack, crypto::CLASSIC_XOR_KEY},
            text::TextEncoding,
        };
        let prefix = "冰".repeat(510);
        let text = format!("[name2]\n`技能`\n[explain]\n`{prefix}\\n雪山`\n");
        let source = RwLock::new(Source::Classic(ClassicPack::from_memory_files(
            b"row-skill".to_vec(),
            1,
            CLASSIC_XOR_KEY,
            TextEncoding::UTF8,
            &[("test.skl", text.as_bytes())],
        )));
        let row = FilePreview::read(
            &source,
            None,
            &mut Thumbnails::default(),
            &OnceLock::new(),
            "test.skl",
            || true,
        )
        .unwrap();
        assert_eq!(row.name.as_deref(), Some("技能"));
        assert_eq!(row.description.unwrap(), format!("{prefix}\n雪…"));
    }

    #[test]
    fn remount_invalidates_results_but_holds_the_slot_until_exit() {
        use crate::core::{
            archive::{classic::ClassicPack, crypto::CLASSIC_XOR_KEY},
            text::TextEncoding,
        };

        let mut session = WorkspaceSession::new_ephemeral();
        session.load_source_sync(Source::Classic(ClassicPack::from_memory_files(
            b"row-icon-remount".to_vec(),
            1,
            CLASSIC_XOR_KEY,
            TextEncoding::UTF8,
            &[("item/test.stk", b"[name]\n`Test`\n")],
        )));
        let dir =
            std::env::temp_dir().join(format!("arad_forge_preview_remount_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("sprite_item.npk"), b"").unwrap();
        session.mount_image_packs(&dir).unwrap();
        let mut icons = RowIcons::default();
        icons.prepare(&session);

        let (tx, results) = mpsc::channel();
        let live = Arc::new(AtomicUsize::new(1));
        icons.pending = Some(PendingPreviews {
            results,
            paths: vec!["item/test.stk".into()].into(),
            live: live.clone(),
            restore_thumbnails: true,
        });
        session.mount_image_packs(&dir).unwrap();
        icons.prepare(&session);

        assert!(icons.pending.is_some());
        assert_eq!(live.load(Ordering::Relaxed), 0);
        tx.send((vec![(0, FilePreview::default())], Thumbnails::default()))
            .unwrap();
        icons.prepare(&session);
        assert!(icons.pending.is_none());
        assert!(icons.get("item/test.stk").is_none());
        std::fs::remove_dir_all(dir).unwrap();
    }

    fn held_batch(icons: &mut RowIcons) -> mpsc::Sender<PreviewBatch> {
        let (tx, results) = mpsc::channel();
        icons.pending = Some(PendingPreviews {
            results,
            paths: vec!["a.skl".into(), "b.skl".into(), "c.skl".into()].into(),
            live: Arc::new(AtomicUsize::new(0b111)),
            restore_thumbnails: true,
        });
        tx
    }

    #[test]
    fn frame_union_keeps_shared_rows_and_never_resurrects_cancelled_results() {
        let mut icons = RowIcons::default();
        let tx = held_batch(&mut icons);
        let live = icons.pending.as_ref().unwrap().live.clone();
        for _ in 0..2 {
            icons.visible.clear();
            let mut tree = Vec::new();
            icons.queue_tree_visible(&mut tree, "a.skl");
            icons.collect_visible(tree);
            icons.collect_visible(Vec::new());
            icons.collect_visible(vec!["c.skl".into(), "a.skl".into()]);
            assert_eq!(icons.visible, ["a.skl", "c.skl"]);
            icons.schedule(|| unreachable!());
            assert_eq!(live.load(Ordering::Relaxed), 0b101);
        }
        tx.send((
            (0..3).map(|i| (i, FilePreview::default())).collect(),
            Thumbnails::default(),
        ))
        .unwrap();
        icons.visible.clear();
        icons.collect_visible(vec!["b.skl".into(), "c.skl".into()]);
        icons.schedule(|| unreachable!());
        assert_eq!(live.load(Ordering::Relaxed), 0b100);
        icons.poll();
        assert!(icons.pending.is_none());
        assert_eq!(icons.rows.len(), 1);
        assert!(icons.get("c.skl").is_some());
    }

    #[test]
    fn full_panel_of_new_misses_does_not_displace_another_panels_inflight_rows() {
        let mut icons = RowIcons::default();
        let _tx = held_batch(&mut icons);
        let mut tree = Vec::new();
        for i in 0..LOAD_BATCH {
            icons.queue_tree_visible(&mut tree, &format!("new/{i}.skl"));
        }
        icons.queue_tree_visible(&mut tree, "b.skl");
        icons.collect_visible(tree);
        let mut other = Vec::new();
        icons.queue_visible(&mut other, "c.skl");
        icons.collect_visible(other);
        icons.schedule(|| unreachable!());
        assert_eq!(
            icons.pending.as_ref().unwrap().live.load(Ordering::Relaxed),
            0b110
        );
    }

    #[test]
    fn hidden_panel_and_disconnection_release_slot_for_latest_visible_batch() {
        use crate::core::{
            archive::{classic::ClassicPack, crypto::CLASSIC_XOR_KEY},
            text::TextEncoding,
        };
        let mut session = WorkspaceSession::new_ephemeral();
        session.load_source_sync(Source::Classic(ClassicPack::from_memory_files(
            b"icons".to_vec(),
            1,
            CLASSIC_XOR_KEY,
            TextEncoding::UTF8,
            &[("new.stk", b"[rarity]\n3\n")],
        )));
        let mut icons = RowIcons::default();
        icons.prepare(&session);
        let tx = held_batch(&mut icons);
        let live = icons.pending.as_ref().unwrap().live.clone();
        icons.schedule(|| unreachable!());
        assert_eq!(live.load(Ordering::Relaxed), 0);
        for path in ["other.stk", "new.stk"] {
            icons.prepare(&session);
            icons.collect_visible(vec![path.into()]);
            icons.schedule(|| unreachable!());
            assert!(Arc::ptr_eq(&live, &icons.pending.as_ref().unwrap().live));
        }
        drop(tx);
        icons.prepare(&session);
        assert!(icons.pending.is_none());
        let source = session.source.as_ref().unwrap();
        let guard = source.write().unwrap();
        assert!(
            FilePreview::read(
                source,
                None,
                &mut icons.thumbnails,
                &icons.item_ids,
                "new.stk",
                || true
            )
            .is_none()
        );
        drop(guard);
        let (tx, rx) = mpsc::channel();
        icons.collect_visible(vec!["new.stk".into()]);
        icons.schedule(move || {
            let _ = tx.send(());
        });
        rx.recv_timeout(std::time::Duration::from_secs(10)).unwrap();
        icons.prepare(&session);
        assert_eq!(icons.rows.len(), 1);
        assert_eq!(icons.get("new.stk").unwrap().rarity, Some(3));
    }

    #[test]
    fn full_cache_evicts_only_oldest_rows() {
        let row = |index| (format!("test/{index}.stk"), FilePreview::default());
        let mut icons = RowIcons::default();
        icons.store_batch((0..CACHE_LIMIT).map(row).collect());
        icons.store_batch(vec![row(1), row(CACHE_LIMIT)]);

        assert_eq!(icons.rows.len(), CACHE_LIMIT);
        assert_eq!(icons.insertion_order.len(), CACHE_LIMIT);
        assert!(icons.get("test/0.stk").is_none());
        assert!(icons.get("test/1.stk").is_some());
        assert!(icons.get(&row(CACHE_LIMIT).0).is_some());
    }
}

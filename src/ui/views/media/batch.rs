// SPDX-License-Identifier: GPL-3.0-only
//! A batch snapshots its selection before the folder picker opens. One worker
//! encodes a frame at a time; no Vec of decoded full-size canvases is built.
use super::{FramePixels, MediaViewerState, Ui};
use crate::core::media::{ImgDocument, encode_rgba_png};
use crate::service::WorkspaceSession;
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicUsize, Ordering},
    mpsc,
};

pub(super) struct Batch {
    stem: String,
    indices: Vec<usize>,
    source: Source,
}

enum Source {
    Animation {
        width: u32,
        height: u32,
        frames: Vec<FramePixels>,
    },
    Image {
        doc: ImgDocument,
        blob: Vec<u8>,
        slots: Vec<Option<usize>>,
        tight: bool,
    },
}

// Resolve a chain only once, even when every link in a long chain was selected.
// None in the memo marks a cycle in the current walk or an already broken link.
// Keep the original output slots separate from the compact list of payloads.
fn image_slots(doc: &ImgDocument, indices: &[usize]) -> (Vec<usize>, Vec<Option<usize>>) {
    let mut memo = std::collections::HashMap::new();
    let mut path = Vec::new();
    let mut targets = Vec::new();
    let mut slots = Vec::with_capacity(indices.len());
    for &index in indices {
        let mut current = index;
        let slot = loop {
            let Some(meta) = doc.frames.get(current) else {
                break None;
            };
            if let Some(&known) = memo.get(&current) {
                break known;
            }
            memo.insert(current, None);
            path.push(current);
            if let Some(link) = meta.link_target() {
                let Ok(next) = usize::try_from(link) else {
                    break None;
                };
                current = next;
            } else if meta.data_size == 0 || meta.width <= 0 || meta.height <= 0 {
                break None;
            } else {
                targets.push(current);
                break Some(targets.len() - 1);
            }
        };
        for visited in path.drain(..) {
            memo.insert(visited, slot);
        }
        slots.push(slot);
    }
    (targets, slots)
}

fn parse_selection(text: &str, total: usize) -> Result<Vec<usize>, String> {
    let number = |s: &str| {
        s.trim()
            .parse::<usize>()
            .ok()
            .filter(|&i| i < total)
            .ok_or_else(|| format!("帧号应为 0 至 {}，例如 0,2-5", total.saturating_sub(1)))
    };
    let mut ranges = Vec::new();
    for part in text.split([',', '，']) {
        let (start, end) = part.split_once('-').unwrap_or((part, part));
        let (start, end) = (number(start)?, number(end)?);
        if start > end {
            return Err("选帧范围的起点不能大于终点".into());
        }
        ranges.push((start, end));
    }
    // Only expand each distinct frame once, even for many overlapping ranges.
    ranges.sort_unstable();
    let mut out = Vec::new();
    let mut next = 0;
    for (start, end) in ranges {
        out.extend(next.max(start)..=end);
        next = next.max(end + 1);
    }
    Ok(out)
}

impl MediaViewerState {
    pub(super) fn batch_controls(
        &mut self,
        ui: &mut Ui<'_>,
        session: &WorkspaceSession,
    ) -> Option<Batch> {
        if let Some(job) = &self.batch_job {
            ui.text(format!(
                "正在导出 {}/{}",
                job.progress.done.load(Ordering::Relaxed),
                job.total
            ))
            .text_sm();
            if ui.button("取消导出").small().ghost().clicked() {
                job.progress.cancelled.store(true, Ordering::Relaxed);
            }
            return None;
        }
        let total = self.frame_ends.len();
        if total <= 1 {
            return None;
        }
        ui.text_input(&mut self.selection)
            .small()
            .w(148)
            .aria_label("导出帧号")
            .placeholder("选帧：0,2-5");
        if ui.button("加入当前帧").small().ghost().clicked() {
            if !self.selection.trim().is_empty() {
                self.selection.push(',');
            }
            self.selection.push_str(&self.frame_idx.to_string());
        }
        if ui.button("全选帧").small().ghost().clicked() {
            self.selection = format!("0-{}", total - 1);
        }
        if !ui
            .button("批量导出 PNG")
            .small()
            .outline()
            .disabled(self.pending_batch.is_some())
            .tooltip("用逗号和短横线选择帧号，从 0 开始。按帧号命名，不覆盖已有文件。")
            .clicked()
        {
            return None;
        }
        match Batch::capture(session, self) {
            Ok(batch) => Some(batch),
            Err(message) => {
                ui.toast(message);
                None
            }
        }
    }
}

impl Batch {
    fn capture(session: &WorkspaceSession, viewer: &MediaViewerState) -> Result<Self, String> {
        let (indices, source) = if let Some(doc) = &session.selected_img {
            let indices = parse_selection(&viewer.selection, doc.frame_count())?;
            let (targets, slots) = image_slots(doc, &indices);
            if targets.is_empty() {
                return Err("所选帧均为空白或链接无效".into());
            }
            let (doc, blob) =
                doc.snapshot_frames(&session.selected_raw, &targets, viewer.palette_idx)?;
            let source = Source::Image {
                doc,
                blob,
                slots,
                tight: viewer.tight_crop,
            };
            (indices, source)
        } else {
            let plan = session
                .selected_ani_rendered
                .as_ref()
                .ok_or("当前动画不可用")?;
            let indices = parse_selection(&viewer.selection, plan.frames.len())?;
            let source = Source::Animation {
                width: plan.width,
                height: plan.height,
                frames: indices
                    .iter()
                    .map(|&i| plan.frames[i].rgba.clone())
                    .collect(),
            };
            (indices, source)
        };
        // Never let an archive entry supply a path, stream name or extension.
        let name = session
            .selected_path
            .as_deref()
            .unwrap_or_default()
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or_default();
        let mut stem: String = name
            .rsplit_once('.')
            .map_or(name, |(s, _)| s)
            .chars()
            .take(60)
            .map(|c| {
                if c.is_alphanumeric() || c == '-' {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        if stem.is_empty() {
            stem.push_str("frame");
        }
        Ok(Self {
            stem,
            indices,
            source,
        })
    }

    fn png(&self, slot: usize) -> Result<Vec<u8>, String> {
        match &self.source {
            Source::Animation {
                width,
                height,
                frames,
            } => encode_rgba_png(*width, *height, &frames[slot].acquire()),
            Source::Image {
                doc, blob, tight, ..
            } => {
                let image = if *tight {
                    doc.decode_frame_tight(blob, slot, 0)
                } else {
                    doc.decode_frame_canvas(blob, slot, 0)
                }?;
                encode_rgba_png(image.width, image.height, &image.rgba)
            }
        }
    }

    fn write(&self, directory: &Path, progress: &Progress) -> Report {
        let mut report = Report::default();
        let mut last_image = None;
        for (slot, &index) in self.indices.iter().enumerate() {
            if progress.cancelled.load(Ordering::Relaxed) {
                report.cancelled = true;
                break;
            }
            let path = directory.join(format!("{}_f{index:04}.png", self.stem));
            match self.write_frame(directory, &path, slot, &mut last_image) {
                Ok(true) => report.written += 1,
                Ok(false) => report.skipped += 1,
                Err(err) => {
                    report.failed += 1;
                    if report.first_error.is_none() {
                        report.first_error = Some(format!("#{index}：{err}"));
                    }
                }
            }
            progress.done.store(slot + 1, Ordering::Relaxed);
        }
        report
    }

    fn write_frame(
        &self,
        directory: &Path,
        path: &Path,
        slot: usize,
        last_image: &mut Option<(usize, Vec<u8>)>,
    ) -> Result<bool, String> {
        if path.exists() {
            return Ok(false);
        }
        // Adjacent aliases can share the encoded PNG as well as the raw bytes.
        // Drop the previous buffer before decoding a different payload.
        let payload = match &self.source {
            Source::Image { slots, .. } => slots[slot].ok_or("空帧或无效的 IMG 链接")?,
            Source::Animation { .. } => slot,
        };
        let png = match last_image.take().filter(|(key, _)| *key == payload) {
            Some((_, bytes)) => bytes,
            None => self.png(payload)?,
        };
        let mut tmp = tempfile::NamedTempFile::new_in(directory).map_err(|e| e.to_string())?;
        tmp.write_all(&png).map_err(|e| e.to_string())?;
        if matches!(self.source, Source::Image { .. }) {
            *last_image = Some((payload, png));
        }
        // The initial existence check only avoids decoding. Enforce no-clobber
        // at publication too, including when two writers race.
        match tmp.persist_noclobber(path) {
            Ok(_) => Ok(true),
            Err(e) if e.error.kind() == ErrorKind::AlreadyExists => Ok(false),
            Err(e) => Err(e.error.to_string()),
        }
    }

    pub(super) fn start(self, dir: PathBuf, waker: cpui::Waker) -> Job {
        let (tx, rx) = mpsc::channel();
        let worker = Arc::new(Progress::default());
        let job = Job {
            progress: worker.clone(),
            total: self.indices.len(),
            rx,
        };
        rayon::spawn(move || {
            let report = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                self.write(&dir, &worker)
            }));
            if let Ok(report) = report {
                let _ = tx.send(report);
            }
            drop(tx);
            waker.wake();
        });
        job
    }
}

#[derive(Default)]
struct Progress {
    done: AtomicUsize,
    cancelled: AtomicBool,
}

pub(super) struct Job {
    progress: Arc<Progress>,
    total: usize,
    rx: mpsc::Receiver<Report>,
}

impl Drop for Job {
    fn drop(&mut self) {
        self.progress.cancelled.store(true, Ordering::Relaxed);
    }
}

impl Job {
    pub(super) fn poll(&self, ui: &mut Ui<'_>) -> Option<(bool, String)> {
        match self.rx.try_recv() {
            Ok(r) => {
                let status = if r.cancelled { "已取消" } else { "完成" };
                let mut message = format!(
                    "批量导出{status}：写入 {}，已存在 {}，失败 {}",
                    r.written, r.skipped, r.failed
                );
                if let Some(err) = r.first_error {
                    message.push_str(&format!(" · {err}"));
                }
                Some((!r.cancelled && r.failed == 0, message))
            }
            Err(mpsc::TryRecvError::Disconnected) => {
                Some((false, "批量导出中断，请检查输出目录".into()))
            }
            Err(mpsc::TryRecvError::Empty) => {
                ui.request_repaint_after(std::time::Duration::from_millis(150));
                None
            }
        }
    }
}

#[derive(Default)]
struct Report {
    written: usize,
    skipped: usize,
    failed: usize,
    cancelled: bool,
    first_error: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::media::img::RGBA_DECODES;

    #[test]
    fn frame_lists_are_zero_based_checked_and_deduplicated() {
        assert_eq!(
            parse_selection("149,3-5，0, 2-4,5", 150).unwrap(),
            [0, 2, 3, 4, 5, 149]
        );
        for input in ["", ",", "-1", "4-2", "1-150", "1,", "3-4-5", "a"] {
            assert!(parse_selection(input, 150).is_err(), "{input}");
        }
    }

    #[test]
    fn mixed_selection_exports_valid_links_under_their_original_numbers() {
        let mut blob = b"Neople Img File\0".to_vec();
        // 0 -> 1 -> 0, 2 -> 4 -> 5, 3 -> missing, 5 is a raw BGRA pixel.
        blob.extend([76, 0, 2, 6].into_iter().flat_map(i32::to_le_bytes));
        for target in [1, 0, 4, 99, 5] {
            blob.extend([0x11, target].into_iter().flat_map(i32::to_le_bytes));
        }
        blob.extend(
            [0x10, 5, 1, 1, 4, 0, 0, 1, 1]
                .into_iter()
                .flat_map(i32::to_le_bytes),
        );
        blob.extend([3, 2, 1, 255]);
        let mut session = WorkspaceSession::new_ephemeral();
        let doc = ImgDocument::parse(&blob).unwrap();
        assert_eq!(
            image_slots(&doc, &[0, 1, 2, 3, 4, 5]),
            (vec![5], vec![None, None, Some(0), None, Some(0), Some(0)])
        );
        session.selected_img = Some(doc);
        session.selected_raw = blob;
        session.selected_path = Some("mixed.img".into());
        let mut viewer = MediaViewerState {
            selection: "0-5".into(),
            ..Default::default()
        };
        RGBA_DECODES.set(0);
        let batch = Batch::capture(&session, &viewer).unwrap();
        assert_eq!(RGBA_DECODES.get(), 0);
        viewer.selection = "0-1,3".into();
        assert!(Batch::capture(&session, &viewer).is_err());
        let dir = tempfile::tempdir().unwrap();
        let progress = Progress::default();
        let report = batch.write(dir.path(), &progress);
        assert_eq!((report.written, report.skipped, report.failed), (3, 0, 3));
        assert_eq!(RGBA_DECODES.get(), 1);
        assert!(report.first_error.unwrap().starts_with("#0"));
        assert_eq!(progress.done.load(Ordering::Relaxed), 6);
        let expected = encode_rgba_png(1, 1, &[1, 2, 3, 255]).unwrap();
        for i in 0..6 {
            let path = dir.path().join(format!("mixed_f{i:04}.png"));
            if matches!(i, 2 | 4 | 5) {
                assert_eq!(std::fs::read(path).unwrap(), expected);
            } else {
                assert!(!path.exists());
            }
        }
    }

    #[test]
    fn img_export_freezes_palette_crop_and_link_payload_without_decoding() {
        let mut blob = b"Neople Img File\0".to_vec();
        blob.extend([44, 0, 6, 2, 2, 1].into_iter().flat_map(i32::to_le_bytes));
        blob.extend([0, 0, 255, 255]);
        blob.extend(1i32.to_le_bytes());
        blob.extend([255, 0, 0, 128]);
        blob.extend(
            [0x0e, 8, 1, 1, 1, 1, 0, 2, 1, 0x11, 0]
                .into_iter()
                .flat_map(i32::to_le_bytes),
        );
        blob.push(0);
        let mut session = WorkspaceSession::new_ephemeral();
        session.selected_img = Some(ImgDocument::parse(&blob).unwrap());
        session.selected_raw = blob;
        session.selected_path = Some("../nested/face.img".into());
        let mut viewer = MediaViewerState::default();
        viewer.reset_for_document((1, 0), false, true, [100, 100].into_iter());
        viewer.palette_idx = 1;
        viewer.tight_crop = false;
        viewer.selection = "0-1".into();
        RGBA_DECODES.set(0);
        let batch = Batch::capture(&session, &viewer).unwrap();
        assert_eq!(RGBA_DECODES.get(), 0);
        let Source::Image { blob, .. } = &batch.source else {
            unreachable!()
        };
        assert_eq!(blob.len(), 1);
        drop(session);
        let dir = tempfile::tempdir().unwrap();
        let existing = dir.path().join("face_f0000.png");
        std::fs::write(&existing, b"keep").unwrap();
        let progress = Progress::default();
        let report = batch.write(dir.path(), &progress);
        assert_eq!((report.written, report.skipped, report.failed), (1, 1, 0));
        assert_eq!(RGBA_DECODES.get(), 1);
        assert_eq!(std::fs::read(existing).unwrap(), b"keep");
        let expected = encode_rgba_png(2, 1, &[0, 0, 0, 0, 255, 0, 0, 128]).unwrap();
        assert_eq!(
            std::fs::read(dir.path().join("face_f0001.png")).unwrap(),
            expected
        );
        progress.cancelled.store(true, Ordering::Relaxed);
        assert!(batch.write(dir.path(), &progress).cancelled);
    }
}

// SPDX-License-Identifier: GPL-3.0-only
//! Native file drags materialize archive entries only when the receiver asks.

use std::fs::OpenOptions;
use std::io::Write;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, RwLock};

use cpui::{DragOut, Response, Ui, Waker};
use tempfile::TempDir;

use crate::core::archive::Source;
use crate::service::session::{MAX_EDITOR_BYTES, batch::validate_export_path};

const MAX_TEMP_BYTES: usize = 256 * 1024 * 1024;
const MAX_TEMP_FILES: usize = 128;

#[derive(Default)]
pub(crate) struct ArchiveDrags {
    state: Arc<Mutex<DragFiles>>,
}

#[derive(Default)]
struct DragFiles {
    // A receiver can still be copying after native drag completion.
    files: Vec<TempDir>,
    bytes: usize,
    error: Option<String>,
}

impl DragFiles {
    fn materialize(&mut self, source: &RwLock<Source>, path: &str) -> Result<PathBuf, String> {
        let name = path.rsplit('/').next().unwrap_or(path);
        validate_export_path(name)?;
        let bytes = {
            let source = source.try_read().map_err(|_| "封包正忙，请重试")?;
            let size = source.entry_size(path).ok_or("包内文件已不存在")?;
            if size > MAX_EDITOR_BYTES {
                return Err("单文件拖出上限为 16 MiB，请使用导出命令".into());
            }
            if self.files.len() >= MAX_TEMP_FILES || size > MAX_TEMP_BYTES - self.bytes {
                return Err("本次运行的拖出暂存空间已达上限，请使用导出命令".into());
            }
            let bytes = source
                .read_file_with_group_limit(path)
                .map_err(|error| format!("{error}，请使用导出命令"))?;
            if bytes.len() != size {
                return Err("未能完整读取包内文件".into());
            }
            bytes
        };
        let folder = tempfile::Builder::new()
            .prefix("arad-forge-drag-")
            .tempdir()
            .map_err(|error| error.to_string())?;
        let file = folder.path().join(name);
        OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&file)
            .and_then(|mut out| out.write_all(&bytes))
            .map_err(|error| error.to_string())?;
        self.files.push(folder);
        self.bytes += bytes.len();
        Ok(file)
    }
}

impl ArchiveDrags {
    pub(crate) fn take_error(&self) -> Option<String> {
        self.state.lock().unwrap().error.take()
    }
    pub(super) fn entry(
        &self,
        ui: &mut Ui<'_>,
        row: &Response,
        source: Option<&Arc<RwLock<Source>>>,
        path: &str,
        waker: &Waker,
    ) {
        let Some(source) = source else {
            return;
        };
        ui.drag_out(row, || {
            DragOut::files_later(1, self.prepare_entry(source, path, waker.clone()))
        });
    }

    fn prepare_entry(
        &self,
        source: &Arc<RwLock<Source>>,
        path: &str,
        waker: Waker,
    ) -> impl FnOnce() -> Vec<PathBuf> + Send + 'static {
        // A native pasteboard can retain a cancelled provider after the drag ends.
        let source = Arc::downgrade(source);
        let state = Arc::downgrade(&self.state);
        let path = path.to_owned();
        move || {
            let Some(state) = state.upgrade() else {
                return Vec::new();
            };
            let mut state = state.lock().unwrap();
            let result = match source.upgrade() {
                Some(source) => state.materialize(&source, &path),
                None => Err("封包已关闭".into()),
            };
            match result {
                Ok(file) => vec![file],
                Err(error) => {
                    state.error = Some(error);
                    drop(state);
                    waker.wake();
                    Vec::new()
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::archive::{classic::ClassicPack, crypto::CLASSIC_XOR_KEY};
    use crate::core::text::TextEncoding;
    use std::sync::atomic::{AtomicBool, Ordering};

    fn test_source() -> RwLock<Source> {
        RwLock::new(Source::Classic(ClassicPack::from_memory_files(
            b"test".to_vec(),
            1,
            CLASSIC_XOR_KEY,
            TextEncoding::UTF8,
            &[("dir/文件.bin", b"raw"), ("empty.bin", b"")],
        )))
    }

    #[test]
    fn export_uses_one_safe_leaf_and_keeps_each_copy_until_app_exit() {
        let source = test_source();
        let mut drags = DragFiles::default();
        let first = drags.materialize(&source, "dir/文件.bin").unwrap();
        let second = drags.materialize(&source, "dir/文件.bin").unwrap();
        let empty = drags.materialize(&source, "empty.bin").unwrap();
        assert_eq!(first.file_name().unwrap(), "文件.bin");
        assert_ne!(first, second);
        assert_eq!(std::fs::read(&first).unwrap(), b"raw");
        assert_eq!(std::fs::read(&second).unwrap(), b"raw");
        assert_eq!(std::fs::metadata(&empty).unwrap().len(), 0);
        assert!(drags.materialize(&source, "dir/NUL.bin").is_err());
        assert!(drags.materialize(&source, "dir/bad:name").is_err());
        assert!(drags.materialize(&source, "missing.bin").is_err());
        assert_eq!(drags.bytes, 6);
        assert_eq!(drags.files.len(), 3);
        let busy = source.write().unwrap();
        assert!(drags.materialize(&source, "empty.bin").is_err());
        drop(busy);
        drop(drags);
        assert!(!first.exists() && !second.exists() && !empty.exists());
    }

    #[test]
    fn temporary_limits_keep_existing_paths_and_count_empty_files() {
        let source = test_source();
        let mut drags = DragFiles {
            bytes: MAX_TEMP_BYTES - 3,
            ..Default::default()
        };
        let first = drags.materialize(&source, "dir/文件.bin").unwrap();
        assert!(drags.materialize(&source, "dir/文件.bin").is_err());
        for _ in 1..MAX_TEMP_FILES {
            drags.materialize(&source, "empty.bin").unwrap();
        }
        assert!(drags.materialize(&source, "empty.bin").is_err());
        assert_eq!(std::fs::read(first).unwrap(), b"raw");
        assert_eq!(drags.bytes, MAX_TEMP_BYTES);
        assert_eq!(drags.files.len(), MAX_TEMP_FILES);
    }

    #[test]
    fn waiting_provider_keeps_neither_archive_nor_temp_files_alive() {
        let source = Arc::new(test_source());
        let drags = ArchiveDrags::default();
        let flag = Arc::new(AtomicBool::new(false));
        let wake = Arc::clone(&flag);
        let provider = drags.prepare_entry(
            &source,
            "dir/文件.bin",
            Waker::new(move || wake.store(true, Ordering::Relaxed)),
        );
        assert!(drags.state.lock().unwrap().files.is_empty());
        drop(source);
        assert!(provider().is_empty());
        assert!(flag.load(Ordering::Relaxed));
        assert_eq!(drags.take_error().as_deref(), Some("封包已关闭"));

        let source = Arc::new(test_source());
        let wake = Waker::new(|| panic!("no wake after application exit"));
        let files = drags.prepare_entry(&source, "dir/文件.bin", wake.clone())();
        assert_eq!(std::fs::read(&files[0]).unwrap(), b"raw");
        let pending = drags.prepare_entry(&source, "empty.bin", wake);
        drop(drags);
        assert!(!files[0].exists());
        assert!(pending().is_empty());
    }
}

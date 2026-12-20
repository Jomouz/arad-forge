// SPDX-License-Identifier: GPL-3.0-only
//! Multi-format PVF / NKPI / JP2006 / Protected / NPK archive engine.

pub mod classic;
pub(crate) mod compact_paths;
pub mod crypto;
pub mod jp2006;
pub mod lcg;
pub mod lst;
pub mod nkpi;
pub mod npk;
pub mod protected;
pub mod render;
pub(crate) mod row_edit;
pub mod script_name;
pub mod search;
pub mod source;
pub mod tree;

#[cfg(feature = "gui")]
pub(crate) use render::render_plain_text_while;
pub use render::{DecompileMode, Rendered, is_text_like_ext, looks_like_plain_text};
pub use search::{SearchHit, SearchKind, SearchOutcome};
pub use source::{SearchRequest, Source, TextCheckReport, VerifyReport};
pub use tree::{RowKind, TreeIndex, TreeRow};

pub(crate) struct ArchiveSaveError {
    pub stage: &'static str,
    pub message: String,
    pub io: Option<std::io::Error>,
}

impl ArchiveSaveError {
    fn new(stage: &'static str, message: impl Into<String>) -> Self {
        Self {
            stage,
            message: message.into(),
            io: None,
        }
    }

    fn io(stage: &'static str, context: &str, error: std::io::Error) -> Self {
        Self {
            stage,
            message: format!("{context}: {error}"),
            io: Some(error),
        }
    }
}

impl From<&'static str> for ArchiveSaveError {
    fn from(message: &'static str) -> Self {
        Self::new("prepare", message)
    }
}

fn write_archive_copy(
    source: Option<&std::path::Path>,
    dest: &std::path::Path,
    write: impl FnOnce(&mut std::fs::File) -> std::io::Result<()>,
) -> Result<(), ArchiveSaveError> {
    write_verified_archive_copy(source, dest, Publish::Replace, write, |_| Ok(()))
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Publish {
    Replace,
    New,
    #[cfg_attr(not(any(feature = "gui", test)), allow(dead_code))]
    BackUp(OutputVersion),
}

/// The destination the user reviewed. Do not replace a different revision
/// that appeared while the save dialog or archive writer was running.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct OutputVersion {
    len: u64,
    modified: std::time::SystemTime,
    created: Option<std::time::SystemTime>,
}

impl OutputVersion {
    pub(crate) fn inspect(path: &std::path::Path) -> std::io::Result<Option<Self>> {
        use std::io::{Error, ErrorKind};
        match path.symlink_metadata() {
            Ok(meta) if meta.is_file() => Ok(Some(Self::from_metadata(&meta)?)),
            Ok(_) => Err(Error::new(ErrorKind::InvalidInput, "目标必须是普通文件")),
            Err(err) if err.kind() == ErrorKind::NotFound => Ok(None),
            Err(err) => Err(err),
        }
    }

    fn from_metadata(meta: &std::fs::Metadata) -> std::io::Result<Self> {
        Ok(Self {
            len: meta.len(),
            modified: meta.modified()?,
            created: meta.created().ok(),
        })
    }
}

pub(crate) fn check_output_source(
    source: Option<&std::path::Path>,
    dest: &std::path::Path,
) -> Result<(), ArchiveSaveError> {
    fn resolved(path: &std::path::Path) -> Option<std::path::PathBuf> {
        path.canonicalize().ok().or_else(|| {
            let parent = path
                .parent()
                .filter(|parent| !parent.as_os_str().is_empty())
                .unwrap_or_else(|| std::path::Path::new("."));
            Some(parent.canonicalize().ok()?.join(path.file_name()?))
        })
    }

    if source.is_some_and(|source| {
        source == dest || resolved(source).is_some_and(|path| Some(path) == resolved(dest))
    }) {
        return Err(ArchiveSaveError::new(
            "source_equals_destination",
            "不能覆盖当前打开的源文件，请另存为",
        ));
    }
    Ok(())
}

fn backup_output(
    dest: &std::path::Path,
    parent: &std::path::Path,
    version: OutputVersion,
) -> Result<(), ArchiveSaveError> {
    let error = |e| ArchiveSaveError::io("backup", "备份目标文件失败", e);
    check_output_version(dest, version)?;
    let mut old = std::fs::File::open(dest).map_err(error)?;
    let name = dest.file_name().ok_or("无效的目标文件名")?;
    let prefix = if name.len() <= 192 {
        name
    } else {
        std::ffi::OsStr::new("arad-forge")
    };
    let mut backup = tempfile::Builder::new()
        .prefix(prefix)
        .suffix(".bak")
        .tempfile_in(parent)
        .map_err(error)?;
    let size = std::io::copy(&mut old, backup.as_file_mut()).map_err(error)?;
    if size != version.len
        || OutputVersion::from_metadata(&old.metadata().map_err(error)?).map_err(error)? != version
    {
        return Err(ArchiveSaveError::new(
            "destination_changed",
            "备份期间目标文件已变化，请重试",
        ));
    }
    backup.as_file().sync_all().map_err(error)?;
    check_output_version(dest, version)?;
    backup.keep().map_err(|e| error(e.error))?;
    Ok(())
}

fn check_output_version(
    dest: &std::path::Path,
    version: OutputVersion,
) -> Result<(), ArchiveSaveError> {
    let current = OutputVersion::inspect(dest)
        .map_err(|error| ArchiveSaveError::io("destination_check", "无法检查另存目标", error))?;
    if current != Some(version) {
        return Err(ArchiveSaveError::new(
            "destination_changed",
            "目标文件已变化，请重新选择并确认",
        ));
    }
    Ok(())
}

/// Single-entry exports use the same staged, non-clobbering publication as
/// new archive copies. An archive pathname is never a valid export target.
pub(crate) fn write_entry_copy(
    source: Option<&std::path::Path>,
    dest: &std::path::Path,
    bytes: &[u8],
) -> Result<(), String> {
    use std::io::Write;

    write_verified_archive_copy(
        source,
        dest,
        Publish::New,
        |file| file.write_all(bytes),
        |_| Ok(()),
    )
    .map_err(|error| error.message)
}

fn write_verified_archive_copy<T>(
    source: Option<&std::path::Path>,
    dest: &std::path::Path,
    publish: Publish,
    write: impl FnOnce(&mut std::fs::File) -> std::io::Result<()>,
    verify: impl FnOnce(&std::path::Path) -> Result<T, String>,
) -> Result<T, ArchiveSaveError> {
    use std::path::Path;

    check_output_source(source, dest)?;
    if publish == Publish::New && dest.symlink_metadata().is_ok() {
        return Err(ArchiveSaveError::new(
            "destination_exists",
            "输出路径已存在，请另选文件名",
        ));
    }
    if let Publish::BackUp(version) = publish {
        check_output_version(dest, version)?;
    }
    let parent = dest
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    #[cfg(windows)]
    let (resolved_parent, resolved_dest) = {
        // tempfile's Windows rename uses the supplied path directly.
        // Keep the extended-length prefix for destinations beyond MAX_PATH.
        let parent = parent
            .canonicalize()
            .map_err(|e| ArchiveSaveError::io("create_temp", "无法打开输出目录", e))?;
        let dest = parent.join(dest.file_name().ok_or("无效的目标文件名")?);
        (parent, dest)
    };
    #[cfg(windows)]
    let (parent, dest) = (resolved_parent.as_path(), resolved_dest.as_path());
    let mut temp = tempfile::Builder::new()
        .prefix(".arad-forge-")
        .suffix(".tmp")
        .tempfile_in(parent)
        .map_err(|e| ArchiveSaveError::io("create_temp", "无法创建临时封包", e))?;
    write(temp.as_file_mut()).map_err(|e| ArchiveSaveError::io("write", "写入封包失败", e))?;
    temp.as_file()
        .sync_all()
        .map_err(|e| ArchiveSaveError::io("sync", "同步封包失败", e))?;
    let temp = temp.into_temp_path();
    let verified = verify(&temp)
        .map_err(|e| ArchiveSaveError::new("verify_output", format!("输出封包校验失败: {e}")))?;
    check_output_source(source, dest)?;
    if let Publish::BackUp(version) = publish {
        backup_output(dest, parent, version)?;
    }
    let result = match publish {
        Publish::Replace | Publish::BackUp(_) => temp.persist(dest),
        Publish::New => temp.persist_noclobber(dest),
    };
    result.map_err(|e| ArchiveSaveError::io("publish", "发布封包失败", e.error))?;
    Ok(verified)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::io::Write;

    #[test]
    fn archive_write_panic_cleans_up_temp_and_preserves_destination() {
        let temp = tempfile::tempdir().unwrap();
        let dest = temp.path().join("archive.pvf");
        fs::write(&dest, b"existing").unwrap();
        let panic = std::panic::catch_unwind(|| {
            let _ = write_archive_copy(None, &dest, |file| {
                file.write_all(b"incomplete")?;
                panic!("synthetic archive write panic")
            });
        });
        assert!(panic.is_err());
        assert_eq!(fs::read(dest).unwrap(), b"existing");
        assert_eq!(fs::read_dir(temp.path()).unwrap().count(), 1);
    }

    #[test]
    fn archive_publish_new_preserves_a_destination_created_during_verification() {
        let temp = tempfile::tempdir().unwrap();
        let dest = temp.path().join("archive.pvf");
        let result = write_verified_archive_copy(
            None,
            &dest,
            Publish::New,
            |file| file.write_all(b"verified"),
            |staged| {
                assert_eq!(fs::read(staged).unwrap(), b"verified");
                fs::write(&dest, b"concurrent").unwrap();
                Ok(())
            },
        );
        assert!(result.is_err());
        assert_eq!(fs::read(&dest).unwrap(), b"concurrent");
        assert_eq!(fs::read_dir(temp.path()).unwrap().count(), 1);
    }

    #[test]
    fn verified_replacement_retains_the_target_on_write_failure_or_concurrent_edit() {
        let temp = tempfile::tempdir().unwrap();
        let dest = temp.path().join("archive.pvf");
        fs::write(&dest, b"existing").unwrap();
        let version = OutputVersion::inspect(&dest).unwrap().unwrap();
        let write_failure = write_verified_archive_copy(
            None,
            &dest,
            Publish::BackUp(version),
            |_| Err(std::io::Error::other("simulated disk write failure")),
            |_| -> Result<(), String> { unreachable!() },
        )
        .unwrap_err();
        assert_eq!(write_failure.stage, "write");
        assert_eq!(fs::read(&dest).unwrap(), b"existing");
        assert_eq!(fs::read_dir(temp.path()).unwrap().count(), 1);

        let changed = write_verified_archive_copy(
            None,
            &dest,
            Publish::BackUp(version),
            |file| file.write_all(b"candidate"),
            |_| {
                fs::write(&dest, b"changed during verification").unwrap();
                Ok(())
            },
        )
        .unwrap_err();
        assert_eq!(changed.stage, "destination_changed");
        assert_eq!(fs::read(&dest).unwrap(), b"changed during verification");
        assert_eq!(fs::read_dir(temp.path()).unwrap().count(), 1);

        let stale = write_verified_archive_copy(
            None,
            &dest,
            Publish::BackUp(version),
            |_| unreachable!("a stale destination must be rejected before writing"),
            |_| -> Result<(), String> { unreachable!() },
        )
        .unwrap_err();
        assert_eq!(stale.stage, "destination_changed");
        assert_eq!(fs::read(&dest).unwrap(), b"changed during verification");
        assert_eq!(fs::read_dir(temp.path()).unwrap().count(), 1);
    }

    #[test]
    fn verified_replacement_backs_up_a_max_length_filename() {
        let temp = tempfile::tempdir().unwrap();
        let dest = temp.path().join(format!("{}.pvf", "a".repeat(251)));
        fs::write(&dest, b"existing").unwrap();
        let version = OutputVersion::inspect(&dest).unwrap().unwrap();
        write_verified_archive_copy(
            None,
            &dest,
            Publish::BackUp(version),
            |file| file.write_all(b"verified"),
            |_| Ok(()),
        )
        .unwrap_or_else(|error| panic!("{}: {}", error.stage, error.message));
        assert_eq!(fs::read(&dest).unwrap(), b"verified");
        let mut backups = fs::read_dir(temp.path()).unwrap().filter_map(|entry| {
            let path = entry.unwrap().path();
            (path.extension().and_then(|ext| ext.to_str()) == Some("bak")).then_some(path)
        });
        assert_eq!(fs::read(backups.next().unwrap()).unwrap(), b"existing");
        assert!(backups.next().is_none());
    }
}

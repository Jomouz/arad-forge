// SPDX-License-Identifier: GPL-3.0-only
//! Metadata & bookmark catalog: three-tier tag comment library, native comment collector,
//! `PraseInfo.xml` legacy fallback notes, portable annotations, and directory category rules.

pub mod annotations;
pub mod collector;
pub mod dict;
pub mod summary;
pub mod tags;

pub use annotations::{
    AnnotationProfile, FileHover, FileNoteSource, ImportSummary, LeftConvenienceConfig,
    RightConvenienceConfig, SummaryLanguage, UserTagRule,
};
pub use collector::{
    ArchiveTagIndex, extract_tags_from_classic_script, extract_tags_from_nkpi_script,
    extract_tags_from_plain_text, is_foreign_script_name,
};
pub use dict::{
    KNOWN_FILE_TYPE_EXTS, SectionInfo, builtin_dir_note, categorize_path, extract_path_ext,
    file_type_id_to_ext, get_prase_dic, is_classic_script_magic, normalize_rel_path,
};
pub use tags::{
    NativeComment, ResolvedTag, TagEntry, TagStore, clean_bookmark_summary, normalize_tag,
};

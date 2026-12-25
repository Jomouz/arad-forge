// SPDX-License-Identifier: GPL-3.0-only
//! Lazy hierarchical directory tree index and flattened virtual-list rows (`PvfSession.BuildTreeIndex` port),
//! backed by a shared arena-based `CompactPathIndex` so `ProtectedArchive`, `NkpiArchive`, and `TreeIndex`
//! share a single deduplicated copy of directory and basename strings.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use super::compact_paths::CompactPathIndex;
use super::crypto::normalize_archive_path;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum RowKind {
    Dir,
    File,
}

#[derive(Clone, Debug)]
pub struct TreeRow {
    pub depth: usize,
    pub kind: RowKind,
    /// Primary display name (folder segment or file basename).
    pub label: String,
    /// Recursive file count for `RowKind::Dir` (`0` for files).
    pub file_count: usize,
    pub full_path: String,
}

/// Two views of the same unambiguous filename suffix. Neither replaces the
/// original basename or path used for navigation, tooltips and file actions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CompactFileName<'a> {
    pub suffix: &'a str,
    pub stem: &'a str,
}

impl TreeRow {
    pub(crate) fn find_index(rows: &[Self], path: &str, kind: RowKind) -> Option<usize> {
        rows.binary_search_by(|row| {
            row_components(&row.full_path, row.kind)
                .cmp(row_components(path, kind))
                .then_with(|| row.full_path.as_str().cmp(path))
        })
        .ok()
    }
}

pub(super) fn stem(name: &str) -> &str {
    name.rsplit_once('.').map_or(name, |(base, _)| base)
}

/// Compare two stems. Stop at a word boundary or before a number, never
/// in the middle of an ID (including leading zeros).
fn shared_prefix_bytes(first: &str, last: &str) -> u32 {
    const MIN_PREFIX_CHARS: usize = 8;
    let mut cut = 0;
    let mut prev = '\0';
    for (n, ((offset, a), b)) in first.char_indices().zip(last.chars()).enumerate() {
        // Prefer a complete final token (e.g. `2summer03` vs `3summer03`).
        // A bare number is a fallback for series without a useful separator.
        if n >= MIN_PREFIX_CHARS
            && (matches!(prev, '_' | '-' | '.' | ' ')
                || (cut == 0 && !prev.is_ascii_digit() && a.is_ascii_digit() && b.is_ascii_digit()))
        {
            cut = offset;
        }
        if a != b {
            break;
        }
        prev = a;
    }
    cut.try_into().unwrap_or(0)
}

pub(super) fn file_prefix_cuts_from_names<'a>(names: impl Iterator<Item = &'a str>) -> Box<[u32]> {
    let stems: Vec<&'a str> = names.map(stem).collect();
    let mut cuts = vec![0; stems.len()];
    // Files are sorted by basename, not stem. The middle stem can end much
    // earlier (e.g. set.a.txt, set.b, set.c.txt). Check both adjacent pairs.
    let mut pairs = stems
        .windows(2)
        .map(|pair| shared_prefix_bytes(pair[0], pair[1]));
    let mut left = pairs.next().unwrap_or(0);
    for (i, right) in pairs.enumerate() {
        let common = left.min(right);
        left = right;
        if common > 0 {
            for cut in &mut cuts[i..i + 3] {
                *cut = (*cut).max(common);
            }
        }
    }
    if cuts.iter().all(|&cut| cut == 0) {
        return Box::default();
    }
    // One numbered series usually stays strictly ordered after shortening.
    // In that case uniqueness is already proven, without a large hash table.
    let labels = stems.iter().zip(&cuts).map(|(s, &cut)| &s[cut as usize..]);
    if labels.is_sorted_by(|a, b| a < b) {
        return cuts.into_boxed_slice();
    }
    // Compare the exact tokens shown next to notes. Also reserve originals:
    // a collision can restore a longer stem that another row shortened to.
    let mut seen = HashMap::new();
    for (i, &s) in stems.iter().enumerate() {
        let cut = cuts[i] as usize;
        if cut > 0
            && let Some(other) = seen.insert(&s[cut..], i)
        {
            cuts[other] = 0;
            cuts[i] = 0;
        }
    }
    for s in stems {
        if let Some(&i) = seen.get(s) {
            cuts[i] = 0;
        }
    }
    cuts.into_boxed_slice()
}

// The flattened tree is a preorder traversal, with directories before files at each level.
fn row_components(path: &str, kind: RowKind) -> impl Iterator<Item = (RowKind, &str)> {
    let display_path = match kind {
        RowKind::Dir => path,
        RowKind::File => path.trim_start_matches('/'),
    };
    let (parents, label) = display_path
        .rsplit_once('/')
        .map_or((None, display_path), |(parent, label)| {
            (Some(parent), label)
        });
    parents
        .into_iter()
        .flat_map(|parent| parent.split('/'))
        .map(|dir| (RowKind::Dir, dir))
        .chain(std::iter::once((kind, label)))
}

#[derive(Clone, Debug)]
pub struct TreeIndex {
    inner: Arc<CompactPathIndex>,
    pub category_counts: Vec<(&'static str, &'static str, usize)>,
    pub total_files: usize,
}

impl Default for TreeIndex {
    fn default() -> Self {
        Self::from_compact(Arc::new(CompactPathIndex::empty()))
    }
}

impl TreeIndex {
    pub(super) fn from_compact(inner: Arc<CompactPathIndex>) -> Self {
        let category_counts = inner.category_counts.clone();
        let total_files = inner.total_files;
        Self {
            inner,
            category_counts,
            total_files,
        }
    }

    pub fn build<I, S>(paths: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        Self::build_normalized(
            paths
                .into_iter()
                .map(|s| normalize_archive_path(s.as_ref())),
        )
    }

    /// Take ownership of already normalized keys without another separator/case pass.
    pub(super) fn build_normalized(paths: impl Iterator<Item = String>) -> Self {
        Self::from_compact(Arc::new(CompactPathIndex::from_normalized_iter(paths)))
    }

    /// Builder for slice-backed archives whose paths are already normalized.
    pub(super) fn build_normalized_slice<'a, T>(
        items: &'a [T],
        path_of: impl Fn(&'a T) -> &'a str,
    ) -> Self {
        Self::from_compact(Arc::new(CompactPathIndex::from_normalized_slice(
            items, path_of,
        )))
    }

    pub fn dir_count(&self) -> usize {
        self.inner.dir_count()
    }

    pub fn is_empty(&self) -> bool {
        self.inner.is_empty()
    }

    /// Exact directory lookup (without trimming slashes).
    pub fn has_dir(&self, dir: &str) -> bool {
        self.inner.has_dir(dir)
    }

    /// Returns whether `dir` exists as a directory in the archive tree (trimming leading/trailing `/`).
    pub(crate) fn contains_dir(&self, dir: &str) -> bool {
        self.inner.contains_dir(dir)
    }

    pub fn recursive_file_count(&self, dir: &str) -> Option<usize> {
        self.inner.recursive_file_count(dir)
    }

    pub fn dir_file_count(&self, dir: &str) -> usize {
        self.inner.dir_file_count(dir)
    }

    pub fn dir_subdirs(&self, dir: &str) -> Vec<&str> {
        self.inner.dir_subdir_names(dir)
    }

    pub fn dir_subdir_at(&self, dir: &str, idx: usize) -> Option<&str> {
        self.inner.dir_subdir_at(dir, idx)
    }

    pub fn for_each_dir_file_range(
        &self,
        dir: &str,
        start: usize,
        end: usize,
        visit: impl FnMut(&str, &str),
    ) -> usize {
        self.inner.for_each_dir_file_range(dir, start, end, visit)
    }

    pub fn for_each_dir_file(&self, dir: &str, visit: impl FnMut(&str, &str)) {
        let count = self.inner.dir_file_count(dir);
        if count > 0 {
            let _ = self.inner.for_each_dir_file_range(dir, 0, count, visit);
        }
    }

    pub fn for_each_dir(&self, visit: impl FnMut(&str, usize)) {
        self.inner.for_each_dir(visit);
    }

    pub fn dir_files_owned(&self, dir: &str) -> Vec<(String, String)> {
        self.inner.dir_files_owned(dir)
    }

    /// Produces the flattened list of currently visible rows given the set of expanded directory paths.
    pub fn visible_rows(&self, expanded: &HashSet<String>) -> Vec<TreeRow> {
        self.inner.visible_rows(expanded)
    }

    #[cfg(feature = "gui")]
    pub(crate) fn contains_file(&self, path: &str) -> bool {
        self.inner.contains_file(path)
    }

    /// Returns whether `path` (or its leading-`/` legacy variant) exists in the archive tree.
    pub(crate) fn contains_file_or_rooted(&self, path: &str) -> bool {
        self.inner.contains_file_or_rooted(path)
    }

    pub(crate) fn file_path_or_rooted(&self, path: String) -> Option<String> {
        self.inner.file_path_or_rooted(path)
    }

    pub(crate) fn directory_title_path(&self, dir: &str) -> Option<String> {
        self.inner.directory_title_path(dir)
    }

    /// Compute sibling cuts only when a visible file requests them, never on
    /// archive load, tree expansion, or while prefix folding is turned off.
    pub fn compact_file_name(&self, path: &str) -> Option<CompactFileName<'_>> {
        self.inner.compact_file_name(path)
    }

    pub(crate) fn collect_rows(
        &self,
        dir_path: &str,
        depth: usize,
        expanded: &HashSet<String>,
        out: &mut Vec<TreeRow>,
    ) {
        self.inner.collect_rows(dir_path, depth, expanded, out);
    }

    /// Visits indexed file paths starting with `prefix` in deterministic sorted order
    /// without cloning the full archive path list. Stops early when `f` returns `false`.
    pub fn visit_paths_under(&self, prefix: &str, f: &mut impl FnMut(&str) -> bool) {
        self.inner.visit_paths_under(prefix, f);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::catalog::dict::{CATEGORY_RULES, categorize_path};

    #[test]
    fn directory_titles_require_one_direct_same_stem_script() {
        let tree = TreeIndex::build([
            "/monster/dragon/dragon.mob",
            "monster/dragon/dragon.ani",
            "monster/dragon/aaa.mob",
            "monster/dragon/dragon.other.mob",
            "a/a.mob",
            "a/a.skl",
            "b/nested/b.mob",
            "b/boss.mob",
        ]);
        assert_eq!(
            tree.directory_title_path("monster/dragon").as_deref(),
            Some("/monster/dragon/dragon.mob")
        );
        for dir in ["a", "b", "monster", "missing", ""] {
            assert_eq!(tree.directory_title_path(dir), None);
        }
    }

    #[test]
    fn repeated_prefixes_keep_complete_ids_and_word_boundaries_within_a_directory() {
        let tree = TreeIndex::build([
            "a/illustration_set_000120.equ",
            "a/illustration_set_000121.equ",
            "a/illustration_set_000122.equ",
            "a/illustration_set_000123.equ",
            "b/illustration_set_000124.equ",
            "b/illustration_set_000125.equ",
            "b/000000001.str",
            "b/000000002.str",
            "b/000000003.str",
            "b/图标资源_光效组-蓝色.img",
            "b/图标资源_光效组-绿色.img",
            "b/图标资源_光效组-红色.img",
        ]);
        let rows = tree.visible_rows(&HashSet::from(["a".into(), "b".into()]));
        assert!(!tree.inner.has_computed_prefix_cuts(None));
        for row in rows {
            let expected = if row.full_path.starts_with("a/") {
                row.label.strip_prefix("illustration_set_")
            } else {
                row.label.strip_prefix("图标资源_光效组-")
            };
            assert_eq!(
                tree.compact_file_name(&row.full_path)
                    .map(|file| file.suffix),
                expected,
                "{}",
                row.full_path
            );
            assert!(row.full_path.ends_with(&row.label));
        }
    }

    #[test]
    fn ambiguous_short_names_stay_expanded() {
        let tree = TreeIndex::build([
            "first_series001.lst",
            "first_series002.lst",
            "first_series003.lst",
            "other_series001.str",
            "other_series004.lst",
            "other_series005.lst",
            "004.lst",
        ]);
        let suffix = |path: &str| tree.compact_file_name(path).map(|name| name.suffix);
        assert_eq!(suffix("first_series001.lst"), None);
        assert_eq!(suffix("other_series001.str"), None);
        assert_eq!(suffix("first_series002.lst"), Some("002.lst"));
        assert_eq!(suffix("other_series004.lst"), None);
        assert_eq!(suffix("other_series005.lst"), Some("005.lst"));
    }

    #[test]
    fn a_short_middle_stem_cannot_turn_an_extension_into_a_series() {
        let tree = TreeIndex::build([
            "longname.a.etc",
            "longname.b",
            "longname.c.etc",
            "a/longname.a.etc",
            "a/longname.b.etc",
            "a/longname.c.etc",
        ]);
        for file in ["longname.a.etc", "longname.b", "longname.c.etc"] {
            assert_eq!(tree.compact_file_name(file), None);
        }
        assert!(!tree.inner.has_computed_prefix_cuts(Some("a")));
        assert_eq!(
            tree.compact_file_name("a/longname.b.etc"),
            Some(CompactFileName {
                suffix: "b.etc",
                stem: "b"
            })
        );
    }

    #[test]
    fn collisions_restoring_another_shortened_stem_are_not_ambiguous() {
        let tree = TreeIndex::build([
            "001.equ",
            "collection_001.equ",
            "collection_002.equ",
            "collection_003.equ",
            "longprefix_collection_001.equ",
            "longprefix_dawn.equ",
            "longprefix_sunset.equ",
        ]);
        assert_eq!(tree.compact_file_name("collection_001.equ"), None);
        assert_eq!(
            tree.compact_file_name("longprefix_collection_001.equ"),
            None
        );
        assert_eq!(
            tree.compact_file_name("longprefix_dawn.equ").unwrap().stem,
            "dawn"
        );
    }

    #[test]
    fn repeated_prefix_folding_keeps_the_series_number_in_the_last_word() {
        let tree = TreeIndex::build([
            "outfit_a_2summer01.equ",
            "outfit_a_2summer02.equ",
            "outfit_a_2summer03.equ",
            "outfit_a_3summer01.equ",
            "outfit_a_3summer02.equ",
            "outfit_a_3summer03.equ",
        ]);
        for row in tree.visible_rows(&HashSet::new()) {
            assert_eq!(
                tree.compact_file_name(&row.full_path).unwrap().suffix,
                row.label.strip_prefix("outfit_a_").unwrap()
            );
        }
    }

    #[test]
    fn subtree_categories_match_per_file_rules_and_preserve_shared_labels() {
        let mut paths = vec![
            "",
            "root",
            "N_Quest/1",
            "quest/2",
            "QUEST\\dir\\3",
            "//quest/a",
            "/unknown/b",
            "中文/中文",
            "quest",
            "QUest/2",
            "/",
            "equipment//item",
            "quest/",
            "ui2/z",
        ];
        let mut seen = HashSet::new();
        for &(prefix, _) in CATEGORY_RULES {
            assert!(seen.insert(prefix));
            assert!(!prefix.strip_suffix('/').unwrap().contains('/'));
            paths.push(prefix);
        }
        let mut expected = HashMap::<_, usize>::new();
        for path in paths.iter().filter(|p| !p.is_empty()) {
            *expected
                .entry(categorize_path(&normalize_archive_path(path)))
                .or_default() += 1;
        }
        let tree = TreeIndex::build(&paths);
        assert_eq!(tree.recursive_file_count(""), Some(paths.len() - 1));
        assert_eq!(tree.category_counts.len(), CATEGORY_RULES.len() + 1);
        for (_, note, count) in tree.category_counts {
            assert_eq!(count, expected[note], "{note}");
        }
        assert_eq!(
            TreeIndex::build(["ui/a"]).category_counts.len(),
            CATEGORY_RULES.len()
        );
        assert!(TreeIndex::build([""]).is_empty());
    }

    #[test]
    fn compact_slice_builder_matches_iter_builder_and_find_row_first_wins() {
        let normalized: Vec<String> = [
            "",
            "root",
            "n_quest/1",
            "quest/2",
            "quest/dir/3",
            "//quest/a",
            "/unknown/b",
            "中文/中文",
            "quest",
            "quest/2",
            "/",
            "equipment//item",
            "quest/",
            "ui2/z",
            "a/b/c/d.equ",
            "a/b/e.stk",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect();
        let by_iter = TreeIndex::build(&normalized);
        let by_slice = TreeIndex::build_normalized_slice(&normalized, String::as_str);
        assert_eq!(by_slice.total_files, by_iter.total_files);
        assert_eq!(by_slice.category_counts, by_iter.category_counts);
        assert_eq!(by_slice.dir_count(), by_iter.dir_count());
        let mut dirs = Vec::new();
        by_iter.for_each_dir(|d, c| dirs.push((d.to_owned(), c)));
        for (dir, count) in dirs {
            assert_eq!(by_slice.recursive_file_count(&dir), Some(count));
            assert_eq!(by_slice.dir_subdirs(&dir), by_iter.dir_subdirs(&dir));
            assert_eq!(
                by_slice.dir_files_owned(&dir),
                by_iter.dir_files_owned(&dir)
            );
        }
        // Duplicate "quest/2" at rows 3 and 9 -> first row (3) wins.
        assert_eq!(by_slice.inner.find_row("quest/2"), Some(3));
        assert_eq!(by_slice.inner.find_row("//quest/a"), Some(5));
        assert_eq!(by_slice.inner.find_row("/unknown/b"), Some(6));
        assert_eq!(by_slice.inner.find_row("/"), Some(10));
        assert_eq!(by_slice.inner.find_row("equipment//item"), Some(11));
        assert_eq!(by_slice.inner.find_row("quest/"), Some(12));
        for (i, expected) in normalized.iter().enumerate() {
            assert_eq!(&by_slice.inner.path_string(i), expected);
        }
    }
}

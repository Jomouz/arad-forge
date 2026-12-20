// SPDX-License-Identifier: GPL-3.0-only
//! Read-only multi-NPK `ImagePacks2` asset library.
//!
//! Resolution pipeline (ported from `ImagePackLibrary.cs` & `PathFinder.cs`):
//! 1. Normalize logical `.img` path to lowercase `"sprite/..."`
//! 2. Check bounded in-memory `.img` blob cache and negative missing cache
//! 3. Probe candidate NPK filenames derived from path prefixes (`sprite_a_b_c.npk`, `sprite_a_b.npk`, ...)
//!    plus `sprite_interface.npk` / `sprite_interface2.npk`
//! 4. Lazy prefix-scoped header index scan (`AssetTable` — no mmap handle leak!),
//!    followed by full directory header scan on first fallback miss.
//! 5. Try the same IMG filename one directory up when it belongs to that directory's named pack.

mod index_cache;

pub use index_cache::IndexCacheStats;

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, RwLock};

use crate::core::archive::npk::{NpkArchive, normalize_img_path};

use super::img::{DecodedImage, ImgDocument, ImgVersion};

const MAX_CACHED_IMGS: usize = 128;
const MAX_CACHED_IMG_BYTES: usize = 48 * 1024 * 1024;
const MAX_OWNED_INDEX_BYTES: usize = 128 * 1024;
const MAX_MAPPED_IMGS: usize = 4;
const MAX_OPEN_ARCHIVES: usize = 48;
const MAX_MISSING: usize = 2048;

// Foreground lookups run to completion. A background row can lose interest
// once, and must never publish an incomplete scan as a cache miss.
type Interest<'a> = Option<&'a (dyn Fn() -> bool + Sync)>;

/// Resolved & decoded `.img` frame along with source metadata.
#[derive(Clone, Debug)]
pub struct ImgResolveResult {
    pub normalized_path: String,
    pub npk_name: String,
    pub version: ImgVersion,
    pub total_frames: usize,
    pub requested_frame: usize,
    pub image: DecodedImage,
}

#[derive(Default)]
struct PackCache {
    /// Normalized `.img` path -> actual on-disk `.npk` path.
    img_to_npk: BTreeMap<String, Arc<Path>>,
    /// Advertised filenames whose NPK rows carry no payload.
    empty_imgs: HashSet<String>,
    indexed_packs: HashSet<String>,
    failed_packs: usize,
    stats: IndexCacheStats,
    /// Prefixes already scanned via header reads (e.g. `"sprite_item"`).
    indexed_prefixes: HashSet<String>,
    /// Whether the full directory scan fallback has already run.
    full_index_built: bool,
    /// Bounded cache of open mmap-backed `NpkArchive`s (evicts on overflow).
    archives: HashMap<PathBuf, Arc<NpkArchive>>,
    archive_order: VecDeque<PathBuf>,
    img_blobs: HashMap<String, Arc<ImgAsset>>,
    img_order: VecDeque<String>,
    img_blob_bytes: usize,
    // Oversized entries borrow already-open archives, never extra mappings.
    mapped_imgs: VecDeque<Arc<ImgAsset>>,
    /// Negative cache for `.img` paths not found in this library.
    missing: HashSet<String>,
}

impl PackCache {
    fn cached_img(&self, norm: &str) -> Option<&Arc<ImgAsset>> {
        self.img_blobs.get(norm).or_else(|| {
            self.mapped_imgs.iter().find(
                |asset| matches!(&asset.storage, ImgStorage::Mapped { path, .. } if path == norm),
            )
        })
    }
}

enum ImgStorage {
    Owned(Arc<Vec<u8>>),
    Mapped {
        archive: Arc<NpkArchive>,
        path: String,
    },
}

pub(super) struct ImgAsset {
    storage: ImgStorage,
    npk_name: String,
    document: OnceLock<Result<Arc<ImgDocument>, String>>,
}

impl ImgAsset {
    pub(super) fn bytes(&self) -> &[u8] {
        match &self.storage {
            ImgStorage::Owned(bytes) => bytes,
            // Checked on insertion; the path and archive are immutable.
            ImgStorage::Mapped { archive, path } => {
                archive.read_slice(path).expect("validated IMG entry")
            }
        }
    }

    fn document(&self) -> Result<Arc<ImgDocument>, String> {
        if let Some(result) = self.document.get() {
            return result.clone();
        }
        let result = ImgDocument::parse(self.bytes()).map(Arc::new);
        // Budget the index itself, not the pixel payload. A large atlas with
        // a small directory can then reuse it even after an ANI weak reference
        // expires. Conversely, don't retain a small file's huge V6 palettes.
        let cacheable = result.as_ref().map_or(true, |doc| match self.storage {
            ImgStorage::Owned(_) => {
                doc.frame_count() <= 2048 && doc.index_bytes() <= MAX_OWNED_INDEX_BYTES
            }
            ImgStorage::Mapped { .. } => {
                doc.frame_count() <= 8192
                    && doc.palettes.iter().map(Vec::len).sum::<usize>() <= 65_536
            }
        });
        if cacheable {
            return self.document.get_or_init(|| result).clone();
        }
        result
    }
}

/// Thread-safe, read-only `ImagePacks2` library handle.
pub struct ImagePackLibrary {
    root: PathBuf,
    stamp: DirectoryStamp,
    /// Lowercase filename (`sprite_item.npk`) -> actual on-disk path.
    name_index: HashMap<String, Arc<Path>>,
    // Only serialize header scans. Image cache hits and direct pack probes can continue.
    index_scan: Mutex<()>,
    cache_dir: Option<PathBuf>,
    cache: RwLock<PackCache>,
}

impl ImagePackLibrary {
    /// Validates and opens an `ImagePacks2` directory (accepting either `ImagePacks2` directly
    /// or a parent client root containing `ImagePacks2`).
    pub fn open(configured: &Path) -> Option<Self> {
        Self::open_with_cache(configured, index_cache::directory())
    }

    fn open_with_cache(configured: &Path, cache_dir: Option<PathBuf>) -> Option<Self> {
        let root = Self::resolve_root(configured)?;
        let library = Self::generation(root, cache_dir).ok()?;
        (library.npk_count() != 0).then_some(library)
    }

    /// Directory changes replace a whole generation, never individual caches:
    /// a worker finishing against the old Arc cannot repopulate the new index.
    pub(crate) fn changed_generation(&self) -> std::io::Result<Option<Self>> {
        if directory_stamp(&self.root, |_| {})? == self.stamp {
            return Ok(None);
        }
        let next = Self::generation(self.root.clone(), self.cache_dir.clone())?;
        Ok((next.stamp != self.stamp).then_some(next))
    }

    fn generation(root: PathBuf, cache_dir: Option<PathBuf>) -> std::io::Result<Self> {
        let mut name_index = HashMap::new();
        let stamp = directory_stamp(&root, |path| {
            if let Some(name) = path.file_name().and_then(|name| name.to_str()) {
                name_index
                    .entry(name.to_ascii_lowercase())
                    .or_insert_with(|| Arc::from(path));
            }
        })?;
        Ok(Self {
            root,
            stamp,
            name_index,
            index_scan: Mutex::new(()),
            cache: RwLock::new(PackCache {
                stats: IndexCacheStats {
                    enabled: cache_dir.is_some(),
                    ..Default::default()
                },
                ..Default::default()
            }),
            cache_dir,
        })
    }

    /// Auto-discovers an `ImagePacks2` folder near a PVF / archive file path.
    pub fn discover_near(archive_path: &Path) -> Option<Self> {
        let mut candidates: Vec<PathBuf> = Vec::new();
        let mut push_unique = |p: PathBuf| {
            if !candidates.iter().any(|c| c == &p) {
                candidates.push(p);
            }
        };

        if let Some(dir) = archive_path.parent() {
            let is_npk_file = archive_path
                .extension()
                .and_then(|s| s.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("npk"));
            let dir_is_imagepacks = dir
                .file_name()
                .and_then(|s| s.to_str())
                .is_some_and(|n| n.eq_ignore_ascii_case("imagepacks2"));
            push_unique(dir.join("ImagePacks2"));
            if !is_sound_packs(dir)
                && (is_npk_file || dir_is_imagepacks || npk_files(dir).nth(15).is_some())
            {
                push_unique(dir.to_path_buf());
            }
            let mut cur = dir.parent();
            for _ in 0..3 {
                let Some(anc) = cur else { break };
                push_unique(anc.join("ImagePacks2"));
                cur = anc.parent();
            }
        }

        for cand in candidates {
            if let Some(lib) = Self::open(&cand) {
                return Some(lib);
            }
        }
        None
    }

    /// Resolves a configured path to the actual directory containing `.npk` packs.
    pub fn resolve_root(configured: &Path) -> Option<PathBuf> {
        if !configured.is_dir() || is_sound_packs(configured) {
            return None;
        }
        // Check direct child named `ImagePacks2` (case-insensitive).
        let nested = configured.join("ImagePacks2");
        if nested.is_dir() && npk_files(&nested).next().is_some() {
            return Some(nested);
        }
        if npk_files(configured).next().is_some() {
            return Some(configured.to_path_buf());
        }
        if let Ok(rd) = std::fs::read_dir(configured) {
            for entry in rd.flatten() {
                let p = entry.path();
                if p.file_name()
                    .and_then(|s| s.to_str())
                    .is_some_and(|n| n.eq_ignore_ascii_case("imagepacks2"))
                    && npk_files(&p).next().is_some()
                {
                    return Some(p);
                }
            }
        }
        None
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn npk_count(&self) -> usize {
        self.stamp.count
    }

    /// NPK paths whose names correspond to this sprite directory or a subdirectory.
    pub fn packs_for_directory(&self, directory: &str) -> impl Iterator<Item = &Path> {
        let stem = directory.trim_end_matches('/').replace('/', "_");
        self.name_index.iter().filter_map(move |(name, path)| {
            let suffix = name.strip_prefix(&stem)?;
            (suffix == ".npk" || suffix.starts_with('_')).then_some(path.as_ref())
        })
    }

    /// Returns per-mount persistent index counters without triggering a scan.
    pub fn index_cache_stats(&self) -> IndexCacheStats {
        self.cache.read().unwrap_or_else(|e| e.into_inner()).stats
    }

    /// Number of unreadable headers encountered so far on this mount. Does not trigger a scan.
    pub fn failed_index_count(&self) -> usize {
        self.cache
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .failed_packs
    }

    /// Searches indexed `.img` sprite paths across all mounted NPKs (case-insensitive substring).
    pub fn search_img_paths(&self, keyword: &str, limit: usize) -> Vec<(String, String)> {
        self.ensure_index(None, None);
        let kw = keyword.trim().replace('\\', "/").to_ascii_lowercase();
        let guard = self.cache.read().unwrap_or_else(|e| e.into_inner());
        // The ordered index can stop at the requested limit, even for a broad
        // query. Do not collect and sort the whole library on every keystroke.
        guard
            .img_to_npk
            .iter()
            .filter(|(img, _)| img.ends_with(".img") && (kw.is_empty() || img.contains(&kw)))
            .take(limit.clamp(1, 200))
            .map(|(img, npk)| {
                let npk_name = npk
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or("pack.npk")
                    .to_owned();
                (img.clone(), npk_name)
            })
            .collect()
    }

    /// Reads the raw `.img` blob and source `.npk` filename for `img_path`.
    pub fn read_img_blob(&self, img_path: &str) -> Option<(Arc<Vec<u8>>, String)> {
        let norm = normalize_img_path(img_path)?;
        let asset = self.read_img_asset(&norm, None)?;
        // This public API explicitly requests owned bytes. Decoders and ANI
        // playback borrow the mapped payload instead.
        let bytes = match &asset.storage {
            ImgStorage::Owned(bytes) => bytes.clone(),
            ImgStorage::Mapped { .. } => Arc::new(asset.bytes().to_vec()),
        };
        Some((bytes, asset.npk_name.clone()))
    }

    /// Keep the parsed index paired with the exact bytes it describes.
    pub(super) fn img_for_layout(
        &self,
        img_path: &str,
    ) -> Option<(Arc<ImgAsset>, Arc<ImgDocument>)> {
        let norm = normalize_img_path(img_path)?;
        let asset = self.read_img_asset(&norm, None)?;
        let document = asset.document().ok()?;
        Some((asset, document))
    }

    fn read_img_asset(&self, norm: &str, interest: Interest<'_>) -> Option<Arc<ImgAsset>> {
        // Smart template fast path for `%04d` / `%02d%02d` / `%02d` paths: probe direct
        // candidate NPKs before triggering a full-directory scan on a literal `%` miss.
        if norm.contains('%') {
            if let Some(hit) = self.read_img_blob_by_template(norm, interest) {
                return Some(hit);
            }
            for expanded in expand_variation_candidates(norm) {
                if interest.is_some_and(|active| !active()) {
                    return None;
                }
                if expanded != norm
                    && let Some(hit) = self.read_img_blob_exact(&expanded, interest)
                {
                    return Some(hit);
                }
            }
            return self.read_img_blob_exact(norm, interest);
        }
        if let Some(hit) = self.read_img_blob_exact(norm, interest) {
            return Some(hit);
        }
        if interest.is_some_and(|active| !active()) {
            return None;
        }
        self.read_img_blob_in_parent_pack(norm, interest)
    }

    fn read_img_blob_in_parent_pack(
        &self,
        norm: &str,
        interest: Interest<'_>,
    ) -> Option<Arc<ImgAsset>> {
        let (directory, filename) = norm.rsplit_once('/')?;
        if !filename.ends_with(".img") {
            return None;
        }
        let segments: Vec<&str> = directory.split('/').collect();
        if segments.len() < 4 {
            return None;
        }
        // Some PVF references include an extra subdirectory (either the leaf folder
        // or an intermediate folder such as `/boss/`). The preceding exact miss has
        // already indexed all packs. Require the shorter directory's named pack to
        // own the candidate before resolving it.
        let mut candidates = Vec::with_capacity(2);
        // 1) Drop the immediate parent segment: `a/b/c/d/x.img` -> `a/b/c/x.img`.
        let parent_dir = segments[..segments.len() - 1].join("/");
        candidates.push((
            format!("{parent_dir}/{filename}"),
            format!("{}.npk", parent_dir.replace('/', "_")),
        ));
        // 2) Drop one intermediate segment: `a/b/c/boss/d/x.img` -> `a/b/c/d/x.img`.
        if segments.len() >= 5 {
            let mut without_mid = segments[..segments.len() - 2].to_vec();
            without_mid.push(segments[segments.len() - 1]);
            let alt_dir = without_mid.join("/");
            candidates.push((
                format!("{alt_dir}/{filename}"),
                format!("{}.npk", alt_dir.replace('/', "_")),
            ));
        }
        let resolved = {
            let guard = self.cache.read().unwrap_or_else(|e| e.into_inner());
            if guard.img_to_npk.contains_key(norm) || guard.empty_imgs.contains(norm) {
                return None;
            }
            candidates
                .into_iter()
                .find_map(|(candidate, expected_pack)| {
                    guard
                        .img_to_npk
                        .get(&candidate)
                        .is_some_and(|path| pack_name(path) == expected_pack)
                        .then_some(candidate)
                })
        }?;
        self.read_img_blob_exact(&resolved, interest)
    }

    /// Resolves a `%04d` / `%02d%02d` / multi-specifier sprite template by scanning candidate
    /// NPKs and the pack index, prioritizing standard default variants (`0000`, `0001`, ...) so
    /// cold and warm lookups produce identical results.
    fn read_img_blob_by_template(
        &self,
        norm_template: &str,
        interest: Interest<'_>,
    ) -> Option<Arc<ImgAsset>> {
        let pct = norm_template.find('%')?;
        let prefix = &norm_template[..pct];
        let suffix = template_suffix_after_specifiers(&norm_template[pct..]);
        let variations: Vec<String> = expand_variation_candidates(norm_template)
            .into_iter()
            .filter(|v| v != norm_template)
            .collect();
        let dir_prefix = norm_template.rsplit_once('/').map(|(d, _)| d);

        // Probe candidate NPKs derived from the directory prefix of the template.
        let probe_path = format!("{prefix}0000{suffix}");
        for npk_path in self.candidate_npk_files(&probe_path) {
            if interest.is_some_and(|active| !active()) {
                return None;
            }
            if let Some(arc) = self.open_archive(npk_path, interest) {
                let mut matched = None;
                for cand in &variations {
                    if interest.is_some_and(|active| !active()) {
                        return None;
                    }
                    if arc
                        .entries
                        .iter()
                        .any(|e| e.size != 0 && e.path_lower == *cand)
                    {
                        matched = Some(cand.clone());
                        break;
                    }
                }
                if matched.is_none() {
                    matched = arc
                        .entries
                        .chunks(256)
                        .take_while(|_| interest.is_none_or(|check| check()))
                        .flatten()
                        .find(|e| e.size != 0 && matches_img_template(norm_template, &e.path_lower))
                        .map(|e| e.path_lower.clone());
                }
                if let Some(real_path) = matched
                    && let Some(hit) = self.read_img_blob_exact(&real_path, interest)
                {
                    return Some(hit);
                }
            }
        }

        let find_in_index = || -> Option<String> {
            let guard = self.cache.read().unwrap_or_else(|e| e.into_inner());
            for cand in &variations {
                if guard.img_to_npk.contains_key(cand) {
                    return Some(cand.clone());
                }
            }
            guard
                .img_to_npk
                .range(prefix.to_owned()..)
                .take_while(|(k, _)| k.starts_with(prefix))
                .find(|(k, _)| matches_img_template(norm_template, k))
                .map(|(k, _)| k.clone())
        };

        if let Some(real_path) = find_in_index() {
            return self.read_img_blob_exact(&real_path, interest);
        }
        if let Some(dir) = dir_prefix
            && self.ensure_index(Some(dir), interest)
            && let Some(real_path) = find_in_index()
        {
            return self.read_img_blob_exact(&real_path, interest);
        }
        if self.ensure_index(None, interest)
            && let Some(real_path) = find_in_index()
        {
            return self.read_img_blob_exact(&real_path, interest);
        }
        None
    }

    fn read_img_blob_exact(&self, norm: &str, interest: Interest<'_>) -> Option<Arc<ImgAsset>> {
        // Fast path: read-lock cache lookup.
        {
            let guard = self.cache.read().unwrap_or_else(|e| e.into_inner());
            if let Some(hit) = guard.cached_img(norm) {
                return Some(hit.clone());
            }
            if guard.missing.contains(norm) {
                return None;
            }
        }

        // Keep path-derived candidates authoritative even after a search has
        // indexed another archive containing the same logical IMG path.
        for npk_path in self.candidate_npk_files(norm) {
            if interest.is_some_and(|active| !active()) {
                return None;
            }
            if let Some(hit) = self.read_from_npk_and_cache(npk_path, norm, interest) {
                // The archive may have resolved a suffix alias. Only real table
                // rows may enter the searchable index, never the lookup spelling.
                return Some(hit);
            }
        }

        // Lazy prefix-scoped header index scan (e.g. `sprite_item`, `sprite_creature`, `sprite_monster`).
        if let Some(prefix) = two_segment_prefix(norm) {
            if !self.ensure_index(Some(&prefix), interest) {
                return None;
            }
            let scoped = {
                let guard = self.cache.read().unwrap_or_else(|e| e.into_inner());
                guard
                    .img_to_npk
                    .get(norm)
                    .filter(|path| guard.full_index_built || pack_name(path).starts_with(&prefix))
                    .cloned()
            };
            if let Some(npk_path) = scoped
                && let Some(hit) = self.read_from_npk_and_cache(&npk_path, norm, interest)
            {
                return Some(hit);
            }
        }

        // Final fallback: scan remaining NPK headers once (header-only, very fast).
        if !self.ensure_index(None, interest) {
            return None;
        }
        let mapped = {
            let guard = self.cache.read().unwrap_or_else(|e| e.into_inner());
            guard.img_to_npk.get(norm).cloned()
        };
        if let Some(npk_path) = mapped
            && let Some(hit) = self.read_from_npk_and_cache(&npk_path, norm, interest)
        {
            return Some(hit);
        }

        // A direct candidate or a mapped pack may have been interrupted too.
        if interest.is_some_and(|active| !active()) {
            return None;
        }
        // Record negative cache entry.
        let mut guard = self.cache.write().unwrap_or_else(|e| e.into_inner());
        if guard.missing.len() >= MAX_MISSING {
            guard.missing.clear();
        }
        guard.missing.insert(norm.to_owned());
        None
    }

    /// Decodes an IMG frame, falling back to frame zero when the index is out of range.
    /// Set `tight` to return the frame without canvas padding.
    pub fn decode_img_frame(
        &self,
        img_path: &str,
        frame_index: usize,
        tight: bool,
    ) -> Result<ImgResolveResult, String> {
        self.decode_img_frame_impl(img_path, frame_index, tight, true, None)
    }

    pub(crate) fn decode_img_frame_exact(
        &self,
        img_path: &str,
        frame_index: usize,
        interest: Interest<'_>,
    ) -> Result<DecodedImage, String> {
        self.decode_img_frame_impl(img_path, frame_index, true, false, interest)
            .map(|result| result.image)
    }

    /// Decodes an exact frame when in-bounds, wrapping modulo total frames for compact event/avatar IMGs.
    pub(crate) fn decode_img_frame_modulo(
        &self,
        img_path: &str,
        frame_index: usize,
        interest: Interest<'_>,
    ) -> Result<DecodedImage, String> {
        let norm =
            normalize_img_path(img_path).ok_or_else(|| format!("无效的贴图路径: {img_path}"))?;
        let asset = self.resolve_asset(&norm, interest)?;
        let doc = asset.document()?;
        let total_frames = doc.frame_count();
        if total_frames == 0 {
            return Err("IMG 不包含任何帧".into());
        }
        let target = if frame_index < total_frames {
            frame_index
        } else {
            frame_index % total_frames
        };
        doc.decode_frame_tight(asset.bytes(), target, 0)
    }

    pub(crate) fn decode_img_frame_exact_with_metadata(
        &self,
        img_path: &str,
        frame_index: usize,
    ) -> Result<ImgResolveResult, String> {
        self.decode_img_frame_impl(img_path, frame_index, true, false, None)
    }

    /// Obtain positioning metadata without inflating the frame's pixels.
    #[cfg(feature = "gui")]
    pub(crate) fn tight_frame_meta(
        &self,
        img_path: &str,
        frame_index: usize,
        active: &(dyn Fn() -> bool + Sync),
    ) -> Result<super::img::ImgFrameMeta, String> {
        let norm = normalize_img_path(img_path).ok_or("无效的贴图路径")?;
        let asset = self.resolve_asset(&norm, Some(active))?;
        asset.document()?.tight_meta(frame_index).cloned()
    }

    /// Check the resolved frame (including links) before inflating its pixels.
    /// `Ok(None)` means the caller rejected the metadata, not a missing image.
    #[cfg(feature = "gui")]
    pub(crate) fn decode_tight_if(
        &self,
        img_path: &str,
        frame_index: usize,
        active: &(dyn Fn() -> bool + Sync),
        accept: impl FnOnce(&super::img::ImgFrameMeta) -> bool,
    ) -> Result<Option<DecodedImage>, String> {
        let norm = normalize_img_path(img_path).ok_or("无效的贴图路径")?;
        let asset = self.resolve_asset(&norm, Some(active))?;
        let doc = asset.document()?;
        let meta = doc.tight_meta(frame_index)?;
        if !accept(meta) {
            return Ok(None);
        }
        doc.decode_tight_meta(asset.bytes(), meta, 0).map(Some)
    }

    fn resolve_asset(&self, norm: &str, interest: Interest<'_>) -> Result<Arc<ImgAsset>, String> {
        let asset = self.read_img_asset(norm, interest);
        if interest.is_some_and(|active| !active()) {
            return Err("图标请求已取消".into());
        }
        asset.ok_or_else(|| {
            let guard = self.cache.read().unwrap_or_else(|e| e.into_inner());
            if guard.empty_imgs.contains(norm) && !guard.img_to_npk.contains_key(norm) {
                format!("ImagePacks2 中的 IMG 条目为空（0 字节）：{norm}")
            } else if guard.failed_packs != 0 {
                format!(
                    "未找到 {norm}；{} 个 NPK 索引读取失败，请检查文件或重新挂载",
                    guard.failed_packs
                )
            } else {
                format!("在 ImagePacks2 中未找到 {norm}")
            }
        })
    }

    fn decode_img_frame_impl(
        &self,
        img_path: &str,
        frame_index: usize,
        tight: bool,
        fallback_to_first: bool,
        interest: Interest<'_>,
    ) -> Result<ImgResolveResult, String> {
        let norm =
            normalize_img_path(img_path).ok_or_else(|| format!("无效的贴图路径: {img_path}"))?;
        let asset = self.resolve_asset(&norm, interest)?;
        let doc = asset.document()?;
        let total_frames = doc.frame_count();
        if total_frames == 0 {
            return Err("IMG 不包含任何帧".into());
        }
        let target = if frame_index < total_frames {
            frame_index
        } else if fallback_to_first {
            0
        } else {
            return Err(format!(
                "IMG 帧索引越界: {frame_index}（共 {total_frames} 帧）"
            ));
        };
        let image = if tight {
            doc.decode_frame_tight(asset.bytes(), target, 0)?
        } else {
            doc.decode_frame_canvas(asset.bytes(), target, 0)?
        };
        Ok(ImgResolveResult {
            normalized_path: norm,
            npk_name: asset.npk_name.clone(),
            version: doc.version,
            total_frames,
            requested_frame: target,
            image,
        })
    }

    fn read_from_npk_and_cache(
        &self,
        npk_path: &Path,
        norm: &str,
        interest: Interest<'_>,
    ) -> Option<Arc<ImgAsset>> {
        let arc = self.open_archive(npk_path, interest)?;
        let slice = arc.read_slice(norm)?;
        let size = slice.len();
        let storage = if size > MAX_CACHED_IMG_BYTES {
            ImgStorage::Mapped {
                archive: arc,
                path: norm.to_owned(),
            }
        } else if let Some(active) = interest {
            let mut bytes = Vec::with_capacity(slice.len());
            for chunk in slice.chunks(256 * 1024) {
                if !active() {
                    return None;
                }
                bytes.extend_from_slice(chunk);
            }
            ImgStorage::Owned(Arc::new(bytes))
        } else {
            ImgStorage::Owned(Arc::new(slice.to_vec()))
        };
        let npk_name = npk_path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("pack.npk")
            .to_owned();

        let asset = Arc::new(ImgAsset {
            storage,
            npk_name,
            document: OnceLock::new(),
        });
        let mut guard = self.cache.write().unwrap_or_else(|e| e.into_inner());
        if let Some(cached) = guard.cached_img(norm) {
            return Some(cached.clone());
        }
        if let ImgStorage::Mapped { archive, .. } = &asset.storage {
            // Another lookup may already have evicted or reopened this pack.
            if guard
                .archives
                .get(npk_path)
                .is_some_and(|a| Arc::ptr_eq(a, archive))
            {
                if guard.mapped_imgs.len() == MAX_MAPPED_IMGS {
                    guard.mapped_imgs.pop_front();
                }
                guard.mapped_imgs.push_back(asset.clone());
            }
        } else {
            while guard.img_blobs.len() >= MAX_CACHED_IMGS
                || guard.img_blob_bytes + size > MAX_CACHED_IMG_BYTES
            {
                let old = guard
                    .img_order
                    .pop_front()
                    .expect("cached IMG has an insertion order");
                let removed = guard.img_blobs.remove(&old).expect("queued IMG is cached");
                guard.img_blob_bytes -= removed.bytes().len();
            }
            guard.img_blob_bytes += size;
            guard.img_order.push_back(norm.to_owned());
            guard.img_blobs.insert(norm.to_owned(), asset.clone());
        }
        Some(asset)
    }

    fn open_archive(&self, npk_path: &Path, interest: Interest<'_>) -> Option<Arc<NpkArchive>> {
        {
            let guard = self.cache.read().unwrap_or_else(|e| e.into_inner());
            if let Some(a) = guard.archives.get(npk_path) {
                return Some(a.clone());
            }
        }
        let opened = Arc::new(
            NpkArchive::open_while(npk_path, &|| interest.is_none_or(|check| check())).ok()?,
        );
        let mut guard = self.cache.write().unwrap_or_else(|e| e.into_inner());
        if let Some(cached) = guard.archives.get(npk_path) {
            return Some(cached.clone());
        }
        if guard.archives.len() == MAX_OPEN_ARCHIVES {
            let old = guard
                .archive_order
                .pop_front()
                .expect("cached archive has an insertion order");
            guard.mapped_imgs.retain(|asset| {
                !matches!(&asset.storage, ImgStorage::Mapped { archive, .. } if archive.path == old)
            });
            guard.archives.remove(&old);
        }
        guard.archive_order.push_back(npk_path.to_path_buf());
        guard
            .archives
            .insert(npk_path.to_path_buf(), opened.clone());
        Some(opened)
    }

    fn candidate_npk_files<'a>(&'a self, norm: &'a str) -> impl Iterator<Item = &'a Arc<Path>> {
        candidate_npk_names(norm).filter_map(|name| self.name_index.get(&name))
    }

    fn ensure_index(&self, prefix: Option<&str>, interest: Interest<'_>) -> bool {
        let active = || interest.is_none_or(|check| check());
        if !active() {
            return false;
        }
        let complete = |cache: &PackCache| {
            cache.full_index_built
                || prefix.is_some_and(|prefix| cache.indexed_prefixes.contains(prefix))
        };
        {
            let guard = self.cache.read().unwrap_or_else(|e| e.into_inner());
            if complete(&guard) {
                return true;
            }
        }
        // Foreground work can sleep on the mutex. Superseded row requests
        // must be able to leave while a different caller scans the directory.
        let _scan = if let Some(check) = interest {
            loop {
                match self.index_scan.try_lock() {
                    Ok(guard) => break guard,
                    Err(std::sync::TryLockError::Poisoned(e)) => break e.into_inner(),
                    Err(std::sync::TryLockError::WouldBlock) => {
                        if !check() {
                            return false;
                        }
                        std::thread::sleep(std::time::Duration::from_millis(2));
                    }
                }
            }
        } else {
            self.index_scan.lock().unwrap_or_else(|e| e.into_inner())
        };
        if !active() {
            return false;
        }
        let remaining: Vec<_> = {
            let guard = self.cache.read().unwrap_or_else(|e| e.into_inner());
            if complete(&guard) {
                return true;
            }
            self.name_index
                .iter()
                .filter(|(name, _)| {
                    prefix.is_none_or(|prefix| name.starts_with(prefix))
                        && !guard.indexed_packs.contains(*name)
                })
                .collect()
        };
        let mut io_stats = IndexCacheStats::default();
        let disk = self
            .cache_dir
            .as_deref()
            .filter(|_| !remaining.is_empty())
            .and_then(|dir| {
                index_cache::Scan::begin(dir, &self.root, prefix, &active, &mut io_stats)
            });
        index_cache::scan_packs(
            disk.as_ref(),
            &remaining,
            &active,
            |name, path, mut result| {
                // Never invoke the caller's predicate with the cache locked. An interrupted
                // merge leaves only valid positive rows. Replaying them is idempotent; the
                // pack itself is counted and marked complete only after the last batch.
                if !active() {
                    return;
                }
                let mut guard = self.cache.write().unwrap_or_else(|e| e.into_inner());
                if let Some(entries) = result.rows.take() {
                    for (i, entry) in entries.into_iter().enumerate() {
                        if interest.is_some() && i != 0 && i.is_multiple_of(256) {
                            drop(guard);
                            if !active() {
                                return;
                            }
                            guard = self.cache.write().unwrap_or_else(|e| e.into_inner());
                        }
                        if !entry.empty {
                            index_img(&mut guard.img_to_npk, entry.path, path);
                        } else if entry.path.ends_with(".img") {
                            guard.empty_imgs.insert(entry.path);
                        }
                    }
                } else {
                    guard.failed_packs += 1;
                }
                result.count(&mut guard.stats);
                if prefix.is_some() || interest.is_some() {
                    guard.indexed_packs.insert(name.to_owned());
                }
            },
        );
        if active()
            && let Some(disk) = disk
        {
            disk.finish(&self.name_index, &active, &mut io_stats);
        }
        let finished = active();
        let mut guard = self.cache.write().unwrap_or_else(|e| e.into_inner());
        guard.stats.busy += io_stats.busy;
        guard.stats.errors += io_stats.errors;
        guard.stats.writes += io_stats.writes;
        if !finished {
            return false;
        }
        if let Some(prefix) = prefix {
            guard.indexed_prefixes.insert(prefix.to_owned());
        } else {
            guard.full_index_built = true;
            guard.indexed_packs.clear();
            guard.indexed_prefixes.clear();
        }
        drop(guard);
        if prefix.is_none() {
            crate::core::archive::source::reclaim_allocator_memory();
        }
        true
    }
}

fn candidate_npk_names(norm: &str) -> impl Iterator<Item = String> + '_ {
    let stem = norm.strip_suffix(".img").unwrap_or(norm);
    let parts: Vec<_> = stem.split('/').filter(|part| !part.is_empty()).collect();
    let mut names = Vec::with_capacity(parts.len() + 1);
    for take in (1..=parts.len()).rev() {
        let name = format!("{}.npk", parts[..take].join("_"));
        if take == 1 && parts.get(1) == Some(&"interface") {
            names.push("sprite_interface2.npk".to_owned());
        }
        names.push(name);
    }
    names.into_iter()
}

fn pack_name(path: &Path) -> String {
    path.file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase()
}

fn index_img(index: &mut BTreeMap<String, Arc<Path>>, img: String, npk: &Arc<Path>) {
    use std::collections::btree_map::Entry;
    match index.entry(img) {
        Entry::Vacant(entry) => {
            entry.insert(npk.clone());
        }
        Entry::Occupied(mut entry) => {
            if entry.get() == npk {
                return;
            }
            // When headers contain duplicate paths, use the same priority on
            // prefix scans and full scans, independent of enumeration order.
            let prefix = two_segment_prefix(entry.key());
            let rank = |pack: &Path| {
                let name = pack_name(pack);
                let candidate = candidate_npk_names(entry.key()).position(|file| file == name);
                let outside_prefix = !prefix
                    .as_ref()
                    .is_some_and(|prefix| name.starts_with(prefix));
                (candidate.unwrap_or(usize::MAX), outside_prefix, name)
            };
            if rank(npk) < rank(entry.get()) {
                entry.insert(npk.clone());
            }
        }
    }
}

fn two_segment_prefix(norm: &str) -> Option<String> {
    let mut it = norm.split('/').filter(|s| !s.is_empty());
    let a = it.next()?;
    let b = it.next()?;
    Some(format!("{a}_{b}"))
}

/// Skips consecutive printf-style format specifiers (`%04d`, `%02d%02d`, `%s`, etc.)
/// without consuming a literal avatar layer letter like `'d'` in `sg_hair%02d%02dd.img`.
fn template_suffix_after_specifiers(after_pct: &str) -> &str {
    let bytes = after_pct.as_bytes();
    let mut i = 0;
    while i < bytes.len() && bytes[i] == b'%' {
        let mut j = i + 1;
        while j < bytes.len() && bytes[j].is_ascii_digit() {
            j += 1;
        }
        if j < bytes.len() && matches!(bytes[j], b'd' | b'i' | b'u' | b'x' | b'X' | b's') {
            i = j + 1;
        } else {
            break;
        }
    }
    if i < after_pct.len() {
        &after_pct[i..]
    } else {
        ".img"
    }
}

fn matches_img_template(template: &str, candidate: &str) -> bool {
    let mut parts: Vec<&str> = Vec::new();
    let bytes = template.as_bytes();
    let mut i = 0;
    let mut seg_start = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let mut j = i + 1;
            while j < bytes.len() && (bytes[j].is_ascii_digit() || matches!(bytes[j], b'-' | b'+'))
            {
                j += 1;
            }
            if j < bytes.len() && matches!(bytes[j], b'd' | b'i' | b'u' | b'x' | b'X' | b's') {
                parts.push(&template[seg_start..i]);
                i = j + 1;
                seg_start = i;
                continue;
            }
        }
        i += 1;
    }
    parts.push(&template[seg_start..]);
    if parts.len() < 2 {
        return template == candidate;
    }
    let Some(mut rest) = candidate.strip_prefix(parts[0]) else {
        return false;
    };
    let last = *parts.last().unwrap();
    let Some(mid) = rest.strip_suffix(last) else {
        return false;
    };
    rest = mid;
    if rest.contains('/') {
        return false;
    }
    for literal in &parts[1..parts.len() - 1] {
        let Some(pos) = rest.find(literal) else {
            return false;
        };
        rest = &rest[pos + literal.len()..];
    }
    true
}

fn expand_variation_candidates(norm: &str) -> Vec<String> {
    let mut out = Vec::new();
    if norm.contains("%04d") {
        for v in ["0000", "0001", "0100", "0000a"] {
            out.push(norm.replacen("%04d", v, 1));
        }
    } else if norm.contains("%02d%02d") {
        for v in ["0000", "0001", "0100", "0000a"] {
            out.push(norm.replacen("%02d%02d", v, 1));
        }
    } else if norm.contains("%02d") {
        for v in ["00", "01"] {
            out.push(norm.replacen("%02d", v, 1));
        }
    }
    out
}

// Audio archives also use NPK. Never let the generic loose-pack fallback
// shadow a sibling ImagePacks2 or a configured image library.
fn is_sound_packs(dir: &Path) -> bool {
    dir.file_name().is_some_and(|n| {
        n.eq_ignore_ascii_case("SoundPacks") || n.eq_ignore_ascii_case("SoundPacks2")
    })
}

/// On Windows directory enumeration already includes the file type. Only
/// symbolic links need a separate metadata lookup to follow their target.
fn npk_files(dir: &Path) -> impl Iterator<Item = PathBuf> {
    std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            if !path.extension()?.eq_ignore_ascii_case("npk") {
                return None;
            }
            let kind = entry.file_type().ok()?;
            (kind.is_file() || (kind.is_symlink() && path.is_file())).then_some(path)
        })
}

/// A cheap, order-independent change detector, not a substitute for the full
/// table fingerprint used to validate persisted rows. No pack contents are read.
#[derive(Default, PartialEq, Eq)]
struct DirectoryStamp {
    count: usize,
    digest: u64,
}

fn directory_stamp(
    dir: &Path,
    mut include: impl FnMut(PathBuf),
) -> std::io::Result<DirectoryStamp> {
    use std::io::ErrorKind;
    let mut stamp = DirectoryStamp::default();
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(stamp),
        Err(e) => return Err(e),
    };
    for entry in entries {
        let entry = entry?;
        let path = entry.path();
        if !path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("npk"))
        {
            continue;
        }
        // DirEntry reuses enumeration metadata on Windows. Follow file links
        // explicitly so edits at their target are visible as well.
        // A broken or inaccessible file link must not disable the entire
        // library. Root/enumeration errors still abort a generation change.
        let meta = match entry.file_type() {
            Ok(kind) if kind.is_symlink() => path.metadata(),
            Ok(_) => entry.metadata(),
            Err(_) => continue,
        };
        let Ok(meta) = meta else { continue };
        if !meta.is_file() {
            continue;
        }
        let mut hash = DefaultHasher::new();
        path.file_name().hash(&mut hash);
        meta.len().hash(&mut hash);
        meta.modified().ok().hash(&mut hash);
        meta.created().ok().hash(&mut hash);
        stamp.digest ^= hash.finish();
        stamp.count += 1;
        include(path);
    }
    Ok(stamp)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::archive::npk::encrypt_npk_name;
    use crate::core::media::{AniData, AniFrame, img::IMG_PARSES, prepare_ani_frames};
    use std::io::Write;

    const ATLAS: &str = "sprite/test/atlas.img";

    #[test]
    fn sound_packs_never_shadow_a_sibling_image_library() {
        let root = tempfile::tempdir().unwrap();
        let sound = root.path().join("sOuNdPaCkS");
        std::fs::create_dir(&sound).unwrap();
        for i in 0..16 {
            std::fs::write(sound.join(format!("sounds_{i}.npk")), []).unwrap();
        }
        assert!(ImagePackLibrary::open(&sound).is_none());
        let archive = sound.join("sounds_0.npk");
        assert!(ImagePackLibrary::discover_near(&archive).is_none());
        assert!(ImagePackLibrary::discover_near(&sound.join("test.pvf")).is_none());
        let images = root.path().join("ImagePacks2");
        std::fs::create_dir(&images).unwrap();
        std::fs::write(images.join("sprite.npk"), []).unwrap();
        std::fs::write(root.path().join("other.npk"), []).unwrap();
        assert_eq!(
            ImagePackLibrary::discover_near(&archive).unwrap().root(),
            images
        );
        assert_eq!(ImagePackLibrary::open(root.path()).unwrap().root(), images);
    }

    fn atlas(size: usize) -> (tempfile::TempDir, Arc<ImagePackLibrary>, AniData) {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("sprite_test.npk");
        let mut pack = std::fs::File::create(&file).unwrap();
        pack.write_all(b"NeoplePack_Bill\0").unwrap();
        for word in [1, 284, size as u32] {
            pack.write_all(&word.to_le_bytes()).unwrap();
        }
        pack.write_all(&encrypt_npk_name(ATLAS)).unwrap();
        pack.write_all(b"Neople Img File\0").unwrap();
        for word in [36i32, 0, 2, 1, 0x10, 5, 1, 1, 4, 0, 0, 1, 1] {
            pack.write_all(&word.to_le_bytes()).unwrap();
        }
        pack.write_all(&[1, 2, 3, 128]).unwrap();
        pack.set_len((284 + size) as u64).unwrap();
        drop(pack);
        let lib = Arc::new(ImagePackLibrary::open_with_cache(dir.path(), None).unwrap());
        let ani = AniData {
            is_binary: false,
            is_loop: false,
            frames: vec![
                AniFrame {
                    image_path: ATLAS.into(),
                    ..Default::default()
                };
                3
            ],
        };
        (dir, lib, ani)
    }

    #[test]
    #[cfg(feature = "gui")]
    fn frame_preflight_follows_links_before_decoding_bad_payloads() {
        let (_dir, lib, _) = atlas(72);
        // A link to a valid 4x4 frame header with a broken zlib stream.
        let mut img = b"Neople Img File\0".to_vec();
        img.extend(
            [44i32, 0, 2, 2, 0x11, 1, 0x10, 6, 4, 4, 4, 0, 0, 4, 4, 0]
                .into_iter()
                .flat_map(i32::to_le_bytes),
        );
        let asset = Arc::new(ImgAsset {
            storage: ImgStorage::Owned(Arc::new(img)),
            npk_name: String::new(),
            document: OnceLock::new(),
        });
        lib.cache
            .write()
            .unwrap()
            .img_blobs
            .insert(ATLAS.into(), asset);
        let rejected = lib.decode_tight_if(ATLAS, 0, &|| true, |meta| {
            assert_eq!((meta.index, meta.width, meta.height), (1, 4, 4));
            false
        });
        assert!(matches!(rejected, Ok(None)));
        assert!(lib.decode_tight_if(ATLAS, 0, &|| true, |_| true).is_err());
        assert!(
            lib.decode_tight_if(ATLAS, 2, &|| true, |_| panic!())
                .is_err()
        );
    }

    #[test]
    fn reloaded_large_atlas_reuses_its_small_index_across_steps() {
        let (_dir, lib, ani) = atlas(2 * 1024 * 1024 + 1);
        let plan = prepare_ani_frames(&ani, &lib, 3).unwrap();
        // Simulate eviction between planning and playback, keeping the same mount.
        *lib.cache.write().unwrap() = PackCache::default();
        IMG_PARSES.set(0);
        for frame in &plan.frames {
            assert_eq!(frame.rgba.acquire().as_slice(), [3, 2, 1, 128]);
        }
        assert_eq!(IMG_PARSES.get(), 1);
    }

    #[test]
    fn large_palette_table_is_not_retained_even_in_a_small_file() {
        let mut img = b"Neople Img File\0".to_vec();
        img.extend([36i32, 0, 6, 1, 2].into_iter().flat_map(i32::to_le_bytes));
        for _ in 0..2 {
            img.extend(16_384i32.to_le_bytes());
            img.resize(img.len() + 16_384 * 4, 0);
        }
        img.extend(
            [0x0ei32, 5, 1, 1, 2, 0, 0, 1, 1]
                .into_iter()
                .flat_map(i32::to_le_bytes),
        );
        img.extend_from_slice(&[0, 0]);
        let asset = ImgAsset {
            storage: ImgStorage::Owned(Arc::new(img)),
            npk_name: String::new(),
            document: OnceLock::new(),
        };
        assert!(asset.document().unwrap().index_bytes() > MAX_OWNED_INDEX_BYTES);
        assert!(asset.document.get().is_none());
    }

    #[test]
    fn oversized_playback_borrows_the_mapping_until_archive_eviction() {
        let (dir, lib, ani) = atlas(MAX_CACHED_IMG_BYTES + 1);
        let file = dir.path().join("sprite_test.npk");
        let path = ATLAS;
        IMG_PARSES.set(0);
        let plan = prepare_ani_frames(&ani, &lib, 3).unwrap();
        let weak = {
            let cache = lib.cache.read().unwrap();
            assert_eq!(cache.img_blob_bytes, 0);
            let mapped = &cache.archives[&file];
            assert!(std::ptr::eq(
                cache.cached_img(path).unwrap().bytes(),
                mapped.read_slice(path).unwrap()
            ));
            Arc::downgrade(mapped)
        };
        for frame in &plan.frames[..2] {
            assert_eq!(frame.rgba.acquire().as_slice(), [3, 2, 1, 128]);
        }
        assert_eq!(
            lib.decode_img_frame(path, 0, true).unwrap().image.rgba,
            [3, 2, 1, 128]
        );
        assert_eq!(IMG_PARSES.get(), 1);
        for i in 0..MAX_OPEN_ARCHIVES {
            let other = dir.path().join(format!("other_{i}.npk"));
            std::fs::write(&other, b"NeoplePack_Bill\0\0\0\0\0").unwrap();
            lib.open_archive(&other, None).unwrap();
        }
        assert!(weak.upgrade().is_none());
        assert!(lib.cache.read().unwrap().mapped_imgs.is_empty());
        assert_eq!(plan.frames[2].rgba.acquire().as_slice(), [3, 2, 1, 128]);
        assert_eq!(IMG_PARSES.get(), 2);
    }

    #[test]
    fn template_suffix_preserves_literal_d_layer_after_printf_specifiers() {
        assert_eq!(template_suffix_after_specifiers("%02d%02dd.img"), "d.img");
        assert_eq!(template_suffix_after_specifiers("%02d%02df.img"), "f.img");
        assert_eq!(template_suffix_after_specifiers("%04d.img"), ".img");
        assert_eq!(template_suffix_after_specifiers("%02da.img"), "a.img");
        assert!(matches_img_template(
            "sprite/a/body_%02d_part_%02d.img",
            "sprite/a/body_01_part_02.img"
        ));
        assert!(!matches_img_template(
            "sprite/a/body_%04d.img",
            "sprite/a/sub/body_0000.img"
        ));
    }

    #[test]
    fn template_resolution_prefers_default_0000_variant_cold_and_warm() {
        use crate::core::archive::npk::encrypt_npk_name;
        let dir = tempfile::tempdir().unwrap();
        let make_img = |r: u8, g: u8, b: u8| {
            let mut blob = Vec::new();
            blob.extend_from_slice(b"Neople Img File\0");
            blob.extend_from_slice(&36i32.to_le_bytes());
            blob.extend_from_slice(&0i32.to_le_bytes());
            blob.extend_from_slice(&2i32.to_le_bytes());
            blob.extend_from_slice(&1i32.to_le_bytes());
            for v in [0x10i32, 5, 1, 1, 4, 0, 0, 1, 1] {
                blob.extend_from_slice(&v.to_le_bytes());
            }
            blob.extend_from_slice(&[b, g, r, 255]);
            blob
        };
        let img_0001 = make_img(10, 20, 30);
        let img_0000 = make_img(90, 80, 70);
        let mut npk = Vec::new();
        npk.extend_from_slice(b"NeoplePack_Bill\0");
        npk.extend_from_slice(&2u32.to_le_bytes());
        let data_start = 20 + 2 * (8 + 256);
        let off1 = data_start as u32;
        let off0 = (data_start + img_0001.len()) as u32;
        // Put 0001 BEFORE 0000 in the NPK entry table
        npk.extend_from_slice(&off1.to_le_bytes());
        npk.extend_from_slice(&(img_0001.len() as u32).to_le_bytes());
        npk.extend_from_slice(&encrypt_npk_name("sprite/test/body0001.img"));
        npk.extend_from_slice(&off0.to_le_bytes());
        npk.extend_from_slice(&(img_0000.len() as u32).to_le_bytes());
        npk.extend_from_slice(&encrypt_npk_name("sprite/test/body0000.img"));
        npk.extend_from_slice(&img_0001);
        npk.extend_from_slice(&img_0000);
        std::fs::write(dir.path().join("unrelated_pack.npk"), &npk).unwrap();

        let lib = ImagePackLibrary::open(dir.path()).unwrap();
        let cold = lib
            .decode_img_frame("sprite/test/body%04d.img", 0, true)
            .unwrap();
        let warm = lib
            .decode_img_frame("sprite/test/body%04d.img", 0, true)
            .unwrap();
        assert_eq!(cold.image.rgba, [90, 80, 70, 255]);
        assert_eq!(warm.image.rgba, [90, 80, 70, 255]);
    }
}

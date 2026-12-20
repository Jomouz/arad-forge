// SPDX-License-Identifier: GPL-3.0-only
//! Headless visual media preview service (zero GUI dependencies).
//!
//! Manages the mounted `ImagePackLibrary` (`ImagePacks2`), auto-discovery beside opened PVFs,
//! and bounded caching of decoded `.img` / `.ani` preview payloads for instant hover display.

use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::core::media::{
    AniData, FramePixels, ImagePackLibrary, ImgDocument, RenderedAnimation, parse_ani,
    prepare_ani_frames,
};

const MAX_PREVIEW_CACHE: usize = 64;
const MAX_PREVIEW_CACHE_BYTES: usize = 64 * 1024 * 1024;
pub(crate) const MAX_HOVER_ANI_FRAMES: usize = 48;
// The refresh worker takes a bounded slice before cloning. Use the maximum
// length of a Vec<AniFrame>, so no parsed animation loses steps in either path.
pub(crate) const MAX_VIEWER_ANI_FRAMES: usize =
    isize::MAX as usize / size_of::<crate::core::media::AniFrame>();

/// Timing and caption are available before an animation frame is decoded.
#[derive(Clone, Debug)]
pub struct PreviewFrame {
    pub rgba: FramePixels,
    pub delay_ms: u32,
    pub caption: String,
}

/// Ready-to-present preview payload produced by the headless service layer.
#[derive(Clone, Debug)]
pub enum MediaPreview {
    Ready {
        title: String,
        subtitle: String,
        detail: String,
        width: u32,
        height: u32,
        frames: Vec<PreviewFrame>,
        is_animation: bool,
        is_loop: bool,
        can_open_in_pvf: Option<String>,
    },
    NeedsImagePacks {
        title: String,
        hint: String,
        can_open_in_pvf: Option<String>,
    },
    Unavailable {
        title: String,
        reason: String,
        can_open_in_pvf: Option<String>,
    },
}

/// Manages `ImagePacks2` mounting and caches decoded `.img`/`.ani` previews.
#[derive(Default)]
pub struct MediaPreviewService {
    packs: Option<Arc<ImagePackLibrary>>,
    auto_discovered: bool,
    last_pack_check: Option<std::time::Instant>,
    preview_cache: HashMap<String, Arc<MediaPreview>>,
    preview_cache_bytes: usize,
    #[cfg(feature = "gui")]
    preview_revision: u64,
    /// Explicit remounts and workspace resets close pins. Background refreshes
    /// invalidate live lookups only, not independent comparison snapshots.
    #[cfg(feature = "gui")]
    pin_revision: u64,
}

impl MediaPreviewService {
    pub fn packs(&self) -> Option<&Arc<ImagePackLibrary>> {
        self.packs.as_ref()
    }

    /// Standalone MCP has no window loop. Check only on media requests, not on
    /// unrelated operations or on every call of a tight batch.
    pub(super) fn check_for_update(&mut self) -> Option<ImagePackLibrary> {
        let packs = self.packs.as_ref()?;
        if self
            .last_pack_check
            .is_some_and(|t| t.elapsed() < std::time::Duration::from_secs(2))
        {
            return None;
        }
        self.last_pack_check = Some(std::time::Instant::now());
        packs.changed_generation().ok().flatten()
    }

    pub(super) fn install_update(&mut self, library: ImagePackLibrary) {
        self.packs = Some(Arc::new(library));
        self.clear_live_previews();
    }

    pub fn packs_root(&self) -> Option<&Path> {
        self.packs.as_ref().map(|p| p.root())
    }

    pub fn packs_summary(&self) -> Option<String> {
        self.packs.as_ref().map(|p| {
            let tag = if self.auto_discovered {
                "自动"
            } else {
                "手动"
            };
            let failed = p.failed_index_count();
            if failed == 0 {
                format!("{tag} · {} NPK", p.npk_count())
            } else {
                format!("{tag} · {} NPK · {failed} 个索引读取失败", p.npk_count())
            }
        })
    }

    pub fn clear_cache(&mut self) {
        self.clear_live_previews();
        #[cfg(feature = "gui")]
        {
            self.pin_revision = self.preview_revision;
        }
    }

    #[cfg(feature = "gui")]
    pub(crate) fn pin_revision(&self) -> u64 {
        self.pin_revision
    }

    fn clear_live_previews(&mut self) {
        self.preview_cache.clear();
        self.preview_cache_bytes = 0;
        #[cfg(feature = "gui")]
        {
            self.preview_revision = self.preview_revision.wrapping_add(1);
        }
    }

    #[cfg(feature = "gui")]
    pub(crate) fn preview_revision(&self) -> u64 {
        self.preview_revision
    }

    /// Auto-discovers `ImagePacks2` relative to `archive_path`, falling back to `configured_fallback`.
    pub fn auto_mount(
        &mut self,
        archive_path: Option<&Path>,
        configured_fallback: Option<&Path>,
    ) -> Option<String> {
        self.clear_cache();
        self.last_pack_check = None;
        if let Some(p) = archive_path
            && let Some(lib) = ImagePackLibrary::discover_near(p)
        {
            let msg = format!(
                "已挂载 ImagePacks2（{} 个 NPK）：{}",
                lib.npk_count(),
                lib.root().display()
            );
            self.packs = Some(Arc::new(lib));
            self.auto_discovered = true;
            return Some(msg);
        }
        if let Some(fb) = configured_fallback
            && !fb.as_os_str().is_empty()
            && let Some(lib) = ImagePackLibrary::open(fb)
        {
            let msg = format!(
                "已使用预设 ImagePacks2（{} 个 NPK）：{}",
                lib.npk_count(),
                lib.root().display()
            );
            self.packs = Some(Arc::new(lib));
            self.auto_discovered = false;
            return Some(msg);
        }
        self.packs = None;
        self.auto_discovered = false;
        None
    }

    /// Manually mounts a user-chosen `ImagePacks2` (or client root) directory.
    pub fn mount_manual(&mut self, dir: &Path) -> Result<(PathBuf, String), String> {
        let lib = ImagePackLibrary::open(dir).ok_or_else(|| {
            format!(
                "未找到图片包，请选择 ImagePacks2 或其上级目录：{}",
                dir.display()
            )
        })?;
        let resolved = lib.root().to_path_buf();
        let msg = format!("已关联 ImagePacks2（{} 个 NPK）", lib.npk_count());
        self.packs = Some(Arc::new(lib));
        self.auto_discovered = false;
        self.last_pack_check = None;
        self.clear_cache();
        Ok((resolved, msg))
    }

    /// Resolves and caches a single `.img` frame preview (for hover or quick inspect).
    pub fn preview_img(&mut self, raw_path: &str, frame_index: Option<usize>) -> Arc<MediaPreview> {
        self.preview_img_frame(raw_path, frame_index.unwrap_or(0), true)
    }

    #[cfg(feature = "gui")]
    pub(crate) fn preview_img_exact(
        &mut self,
        raw_path: &str,
        frame_index: usize,
    ) -> Arc<MediaPreview> {
        self.preview_img_frame(raw_path, frame_index, false)
    }

    fn preview_img_frame(
        &mut self,
        raw_path: &str,
        requested: usize,
        fallback_to_first: bool,
    ) -> Arc<MediaPreview> {
        let key = format!(
            "img|{}|{requested}|{fallback_to_first}",
            raw_path.to_ascii_lowercase()
        );
        if let Some(hit) = self.preview_cache.get(&key) {
            return hit.clone();
        }

        let title = short_display_name(raw_path);
        let result = match &self.packs {
            None => MediaPreview::NeedsImagePacks {
                title,
                hint: format!("未挂载 ImagePacks2，无法解码 {raw_path}"),
                can_open_in_pvf: None,
            },
            Some(packs) => match if fallback_to_first {
                packs.decode_img_frame(raw_path, requested, true)
            } else {
                packs.decode_img_frame_exact_with_metadata(raw_path, requested)
            } {
                Ok(res) => {
                    let img = res.image;
                    let frame_note = if requested != res.requested_frame {
                        format!(
                            "请求帧 #{requested} 越界，显示 #{} / 共 {} 帧",
                            res.requested_frame, res.total_frames
                        )
                    } else if img.resolved_frame != res.requested_frame {
                        format!(
                            "帧 #{} → #{} / 共 {} 帧",
                            res.requested_frame, img.resolved_frame, res.total_frames
                        )
                    } else {
                        format!("帧 #{} / 共 {} 帧", res.requested_frame, res.total_frames)
                    };
                    let subtitle = format!(
                        "{frame_note}  ·  {}×{}  ·  {}",
                        img.width,
                        img.height,
                        img.format.label()
                    );
                    let detail = format!("{} · {}", res.npk_name, res.version.label());
                    MediaPreview::Ready {
                        title,
                        subtitle,
                        detail,
                        width: img.width,
                        height: img.height,
                        frames: vec![PreviewFrame {
                            rgba: img.rgba.into(),
                            delay_ms: 0,
                            caption: frame_note,
                        }],
                        is_animation: false,
                        is_loop: false,
                        can_open_in_pvf: None,
                    }
                }
                Err(err) => MediaPreview::Unavailable {
                    title,
                    reason: err,
                    can_open_in_pvf: None,
                },
            },
        };

        self.remember(key, result)
    }

    /// Resolves and caches an `.ani` animation preview from PVF raw bytes + optional decompiled text.
    pub fn preview_ani(
        &mut self,
        raw_ref: &str,
        resolved_pvf_path: Option<String>,
        ani_raw_bytes: Option<&[u8]>,
        ani_text: Option<&str>,
    ) -> Arc<MediaPreview> {
        // A same-size edit or a changed string table can alter the resolved frames.
        // Fingerprint both inputs on hover entry, never on each playback tick.
        let mut content = DefaultHasher::new();
        (ani_raw_bytes, ani_text).hash(&mut content);
        let key = format!(
            "ani|{}|{}",
            resolved_pvf_path
                .as_deref()
                .unwrap_or(raw_ref)
                .to_ascii_lowercase(),
            content.finish()
        );
        if let Some(hit) = self.preview_cache.get(&key) {
            return hit.clone();
        }

        let title = short_display_name(resolved_pvf_path.as_deref().unwrap_or(raw_ref));
        let Some(bytes) = ani_raw_bytes else {
            let res = MediaPreview::Unavailable {
                title,
                reason: "当前封包中未找到该 .ani 文件".into(),
                can_open_in_pvf: None,
            };
            return self.remember(key, res);
        };

        let Some(ani) = parse_ani(bytes, ani_text) else {
            let res = MediaPreview::Unavailable {
                title,
                reason: "无法解析该 .ani 文件内容".into(),
                can_open_in_pvf: resolved_pvf_path,
            };
            return self.remember(key, res);
        };

        let first_img = ani
            .frames
            .iter()
            .find(|f| !f.image_path.is_empty())
            .map(|f| f.image_path.as_str())
            .unwrap_or("(无贴图)");

        let result = match &self.packs {
            None => MediaPreview::NeedsImagePacks {
                title,
                hint: format!(
                    "已解析 {} 帧 ({})，引用 {first_img}；需挂载 ImagePacks2 预览",
                    ani.frames.len(),
                    if ani.is_binary {
                        "二进制 ANI"
                    } else {
                        "脚本 ANI"
                    }
                ),
                can_open_in_pvf: resolved_pvf_path,
            },
            Some(packs) => {
                let mut start_frame = 0usize;
                let prepared =
                    prepare_ani_frames(&ani, packs, MAX_HOVER_ANI_FRAMES).or_else(|| {
                        // Delayed-start effects often begin with 50+ blank frames before
                        // the first visible sprite; slide the bounded hover window forward
                        // to the first frame carrying an image path.
                        let first_visible =
                            ani.frames.iter().position(|f| !f.image_path.is_empty())?;
                        if first_visible < MAX_HOVER_ANI_FRAMES {
                            return None;
                        }
                        let window_end =
                            (first_visible + MAX_HOVER_ANI_FRAMES).min(ani.frames.len());
                        let window = AniData {
                            is_binary: ani.is_binary,
                            is_loop: ani.is_loop,
                            frames: ani.frames[first_visible..window_end].to_vec(),
                        };
                        let mut rendered =
                            prepare_ani_frames(&window, packs, MAX_HOVER_ANI_FRAMES)?;
                        rendered.total_declared_frames = ani.frames.len();
                        start_frame = first_visible;
                        Some(rendered)
                    });
                match prepared {
                    Some(rendered) => {
                        animation_to_preview_from(title, rendered, resolved_pvf_path, start_frame)
                    }
                    None => MediaPreview::Unavailable {
                        title,
                        reason: if ani.frames.len() > MAX_HOVER_ANI_FRAMES {
                            format!(
                                "仅预览前 {MAX_HOVER_ANI_FRAMES} 帧 / 共 {} 帧，预览范围内没有可解码的贴图",
                                ani.frames.len()
                            )
                        } else {
                            format!(
                                "已解析 {} 帧，但未能在 ImagePacks2 解码 {first_img}",
                                ani.frames.len()
                            )
                        },
                        can_open_in_pvf: resolved_pvf_path,
                    },
                }
            }
        };

        self.remember(key, result)
    }

    /// Resolve the shared canvas now; even the first RGBA waits for the animation tab.
    pub fn render_ani_for_viewer(&self, ani: &AniData) -> Option<RenderedAnimation<FramePixels>> {
        let packs = self.packs.as_ref()?;
        prepare_ani_frames(ani, packs, MAX_VIEWER_ANI_FRAMES)
    }

    /// Helper for parsing a standalone `.img` blob (e.g. an entry in an opened `.npk`).
    pub fn parse_img_blob(raw: &[u8]) -> Option<ImgDocument> {
        if raw.len() >= 32
            && (raw.starts_with(b"Neople Img File") || raw.starts_with(b"Neople Image File"))
        {
            ImgDocument::parse(raw).ok()
        } else {
            None
        }
    }

    fn remember(&mut self, key: String, val: MediaPreview) -> Arc<MediaPreview> {
        // Charge future resident pixels without decoding a single frame.
        let bytes = match &val {
            MediaPreview::Ready { frames, .. } => frames
                .iter()
                .map(|frame| frame.rgba.cache_bytes() + frame.caption.len())
                .sum(),
            _ => 0,
        };
        let arc = Arc::new(val);
        if bytes > MAX_PREVIEW_CACHE_BYTES {
            return arc;
        }
        if self.preview_cache.len() >= MAX_PREVIEW_CACHE
            || self.preview_cache_bytes + bytes > MAX_PREVIEW_CACHE_BYTES
        {
            self.preview_cache.clear();
            self.preview_cache_bytes = 0;
        }
        self.preview_cache_bytes += bytes;
        self.preview_cache.insert(key, arc.clone());
        arc
    }
}

#[cfg(feature = "gui")]
pub(crate) fn animation_to_preview(
    title: String,
    rendered: RenderedAnimation<FramePixels>,
    can_open_in_pvf: Option<String>,
) -> MediaPreview {
    animation_to_preview_from(title, rendered, can_open_in_pvf, 0)
}

pub(crate) fn animation_to_preview_from(
    title: String,
    rendered: RenderedAnimation<FramePixels>,
    can_open_in_pvf: Option<String>,
    start_frame: usize,
) -> MediaPreview {
    let kind = if rendered.is_binary {
        "二进制 ANI"
    } else {
        "脚本 ANI"
    };
    let count = rendered.frames.len();
    let total = rendered.total_declared_frames;
    let scope = if start_frame > 0 {
        format!("仅预览第 #{start_frame} 起 {count} 帧 / 共 {total} 帧")
    } else if count < total {
        format!("仅预览前 {count} 帧 / 共 {total} 帧")
    } else {
        format!("共 {total} 帧")
    };
    let mode = if rendered.is_loop { "循环" } else { "单次" };
    let subtitle = format!(
        "{scope} · {mode} · {}×{} · {kind}",
        rendered.width, rendered.height
    );
    let detail = if can_open_in_pvf.is_some() {
        "Ctrl+点击 / F12 打开 .ani".to_owned()
    } else if rendered.is_loop {
        "循环播放".to_owned()
    } else {
        "单次动画".to_owned()
    };
    let frames = rendered
        .frames
        .into_iter()
        .enumerate()
        .map(|(i, f)| PreviewFrame {
            rgba: f.rgba,
            delay_ms: f.delay_ms,
            caption: format!(
                "帧 #{} · {}ms · {} #{}",
                start_frame + i,
                f.delay_ms,
                short_display_name(&f.source_img),
                f.source_frame
            ),
        })
        .collect();
    MediaPreview::Ready {
        title,
        subtitle,
        detail,
        width: rendered.width,
        height: rendered.height,
        frames,
        is_animation: true,
        is_loop: rendered.is_loop,
        can_open_in_pvf,
    }
}

#[test]
fn remount_does_not_inherit_previous_library_poll_throttle() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("first.npk"), []).unwrap();
    let mut media = MediaPreviewService::default();
    media.mount_manual(dir.path()).unwrap();
    assert!(media.check_for_update().is_none());
    media.mount_manual(dir.path()).unwrap();
    std::fs::write(dir.path().join("second.npk"), []).unwrap();
    assert_eq!(media.check_for_update().unwrap().npk_count(), 2);
}

#[test]
fn delayed_start_ani_hover_slides_window_to_first_visible_frame() {
    use crate::core::archive::npk::encrypt_npk_name;
    use std::io::Write;

    let dir = tempfile::tempdir().unwrap();
    let npk_path = dir.path().join("sprite_test.npk");
    let mut img = b"Neople Img File\0".to_vec();
    img.extend(
        [36i32, 0, 2, 1, 0x10, 5, 2, 2, 16, 0, 0, 2, 2]
            .into_iter()
            .flat_map(i32::to_le_bytes),
    );
    img.extend_from_slice(&[255u8; 16]);
    let mut npk = std::fs::File::create(&npk_path).unwrap();
    npk.write_all(b"NeoplePack_Bill\0").unwrap();
    for w in [1u32, 284, img.len() as u32] {
        npk.write_all(&w.to_le_bytes()).unwrap();
    }
    npk.write_all(&encrypt_npk_name("sprite/test/late.img"))
        .unwrap();
    npk.write_all(&img).unwrap();
    drop(npk);

    let mut media = MediaPreviewService::default();
    media.mount_manual(dir.path()).unwrap();

    let mut ani_text = String::from("#PVF_File\n[IMAGE PATH]\n\t`test/late.img`\n[/IMAGE PATH]\n");
    for i in 0..52 {
        ani_text.push_str(&format!(
            "[FRAME{i:03}]\n[IMAGE EX]\n\t-1\t0\n[DELAY]\n\t50\n"
        ));
    }
    ani_text.push_str("[FRAME052]\n[IMAGE EX]\n\t0\t0\n[DELAY]\n\t80\n");

    let preview = media.preview_ani(
        "late.ani",
        Some("test/late.ani".into()),
        Some(ani_text.as_bytes()),
        Some(&ani_text),
    );
    assert!(matches!(
        &*preview,
        MediaPreview::Ready {
            width: 2,
            height: 2,
            ..
        }
    ));
}

fn short_display_name(path: &str) -> String {
    let norm = path.replace('\\', "/");
    norm.rsplit('/').next().unwrap_or(path).to_owned()
}

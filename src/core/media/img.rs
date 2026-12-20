// SPDX-License-Identifier: GPL-3.0-only
//! Pure-Rust Neople IMG image decoder supporting:
//! - V1 (`"Neople Image File"`, interleaved `[entry][pixel data]`, e.g. 60US / 2010 / 40jp clients)
//! - V2 (`"Neople Img File"`, contiguous header index + pixel data, e.g. S2 / 70 / S2A5 clients)
//! - V4 (`"Neople Img File"`, single RGBA palette + 8-bit indexed frames, e.g. S4+ clients)
//! - V5 (`"Neople Img File"`, DDS/DXT/raw texture atlases + optional palette & standalone frames)
//! - V6 (`"Neople Img File"`, multi-palette + 8-bit indexed frames, e.g. S4+ avatar variants)
//! - V7 (`"Neople Img File"`, DDS/DXT atlases + optional 2D LUT multi-palette texture)
//!
//! Frame & atlas format details include:
//! - `0x0E` with `comp=5` is raw 16-bit ARGB1555 (even in V4/V5/V6), whereas `comp=6`/`8` with a
//!   non-empty palette is 8-bit Palette8
//! - V4/V6 with an empty palette decodes `0x0E` as 16-bit ARGB1555
//! - V5/V7 uncompressed DDS atlases (`comp_size == 0`) use `uncomp_size` on disk
//! - Standalone DXT1/3/5 (`0x12..0x14`) & A8/Palette8 (`0x17`) frames and `comp=8` raw palette frames

use std::collections::VecDeque;
use std::io::Read;
use std::sync::{Arc, Mutex, OnceLock};

use flate2::bufread::ZlibDecoder;

use super::canvas::{RgbaSurface, RgbaSurfaceMut, blit_rgba_on_clear};

const ATLAS_CACHE_MAX_ENTRIES: usize = 4;
const ATLAS_CACHE_MAX_BYTES: usize = 128 * 1024 * 1024 + 1024;

#[derive(Clone, Copy, PartialEq, Eq)]
struct AtlasCacheKey {
    raw_len: usize,
    uncomp_size: usize,
    crc32: u32,
    head: [u8; 16],
    tail: [u8; 16],
}

impl AtlasCacheKey {
    fn from_raw(raw: &[u8], uncomp_size: usize) -> Self {
        let mut head = [0u8; 16];
        let mut tail = [0u8; 16];
        let h_len = raw.len().min(16);
        head[..h_len].copy_from_slice(&raw[..h_len]);
        let t_start = raw.len().saturating_sub(16);
        let t_len = raw.len() - t_start;
        tail[..t_len].copy_from_slice(&raw[t_start..]);
        let crc32 = if raw.len() > 65_536 {
            let mut hasher = crc32fast::Hasher::new();
            let mid = (raw.len() / 2).saturating_sub(8192);
            hasher.update(&raw[..16_384]);
            hasher.update(&raw[mid..mid + 16_384]);
            hasher.update(&raw[raw.len() - 16_384..]);
            hasher.finalize()
        } else {
            crc32fast::hash(raw)
        };
        Self {
            raw_len: raw.len(),
            uncomp_size,
            crc32,
            head,
            tail,
        }
    }
}

struct AtlasCache {
    entries: VecDeque<(AtlasCacheKey, Arc<[u8]>)>,
    total_bytes: usize,
}

fn v5_atlas_cache() -> &'static Mutex<AtlasCache> {
    static CACHE: OnceLock<Mutex<AtlasCache>> = OnceLock::new();
    CACHE.get_or_init(|| {
        Mutex::new(AtlasCache {
            entries: VecDeque::with_capacity(ATLAS_CACHE_MAX_ENTRIES),
            total_bytes: 0,
        })
    })
}

fn v5_atlas_cache_get(key: AtlasCacheKey) -> Option<Arc<[u8]>> {
    let mut guard = v5_atlas_cache().lock().unwrap_or_else(|e| e.into_inner());
    let pos = guard.entries.iter().position(|(k, _)| *k == key)?;
    let entry = guard.entries.remove(pos)?;
    let data = Arc::clone(&entry.1);
    guard.entries.push_back(entry);
    Some(data)
}

fn v5_atlas_cache_put(key: AtlasCacheKey, data: Arc<[u8]>) {
    if data.len() > ATLAS_CACHE_MAX_BYTES {
        return;
    }
    let mut guard = v5_atlas_cache().lock().unwrap_or_else(|e| e.into_inner());
    if let Some(pos) = guard.entries.iter().position(|(k, _)| *k == key)
        && let Some((_, old)) = guard.entries.remove(pos)
    {
        guard.total_bytes = guard.total_bytes.saturating_sub(old.len());
    }
    while guard.entries.len() >= ATLAS_CACHE_MAX_ENTRIES
        || guard.total_bytes.saturating_add(data.len()) > ATLAS_CACHE_MAX_BYTES
    {
        let Some((_, evicted)) = guard.entries.pop_front() else {
            break;
        };
        guard.total_bytes = guard.total_bytes.saturating_sub(evicted.len());
    }
    guard.total_bytes = guard.total_bytes.saturating_add(data.len());
    guard.entries.push_back((key, data));
}

const TYPE_ARGB1555: i32 = 0x0E;
const TYPE_ARGB4444: i32 = 0x0F;
const TYPE_ARGB8888: i32 = 0x10;
const TYPE_LINK: i32 = 0x11;
const TYPE_DXT1_ALT0: i32 = 0x11;
const TYPE_DXT1: i32 = 0x12;
const TYPE_DXT3: i32 = 0x13;
const TYPE_DXT5: i32 = 0x14;
const TYPE_DXT1_ALT1: i32 = 0x15;
const TYPE_DXT1_ALT2: i32 = 0x16;
const TYPE_PALETTE8: i32 = 0x17;

const ENTRY_SIZE: usize = 36;
const V5_ATLAS_ENTRY_SIZE: usize = 64;
const V5_DDS_RECORD_SIZE: usize = 28;
const DDS_HEADER_SIZE: usize = 128;
const DDS_DX10_HEADER_SIZE: usize = 148;
const LINK_ENTRY_SIZE: usize = 8;
const MAX_FRAMES: usize = 65_536;
// Bound each RGBA allocation by area. Wide map sprites can exceed 2048 pixels
// along one axis while still fitting the same memory budget.
const MAX_FRAME_PIXELS: usize = 4096 * 4096;
const MAX_ATLAS_DIM: u32 = 16_384;
const MAX_ATLAS_UNCOMPRESSED_BYTES: usize = 128 * 1024 * 1024 + 1024;

fn valid_dimensions(width: i32, height: i32) -> bool {
    width > 0 && height > 0 && i64::from(width) * i64::from(height) <= MAX_FRAME_PIXELS as i64
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImgVersion {
    V1,
    V2,
    V4,
    V5,
    V6,
    V7,
}

impl ImgVersion {
    pub const fn label(self) -> &'static str {
        match self {
            Self::V1 => "V1",
            Self::V2 => "V2",
            Self::V4 => "V4 (调色板)",
            Self::V5 => "V5 (DDS/DXT 图集)",
            Self::V6 => "V6 (多调色板)",
            Self::V7 => "V7 (DDS/LUT 图集)",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImgPixelFormat {
    Argb1555,
    Argb4444,
    Argb8888,
    Dxt1,
    Dxt3,
    Dxt5,
    Palette8,
    Link(i32),
}

impl ImgPixelFormat {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Argb1555 => "ARGB1555",
            Self::Argb4444 => "ARGB4444",
            Self::Argb8888 => "ARGB8888",
            Self::Dxt1 => "DXT1 (BC1)",
            Self::Dxt3 => "DXT3 (BC2)",
            Self::Dxt5 => "DXT5 (BC3)",
            Self::Palette8 => "8-bit 索引色",
            Self::Link(_) => "Link 引用帧",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct V5AtlasSlice {
    pub atlas_width: u32,
    pub atlas_height: u32,
    pub uncomp_size: usize,
    pub left: u32,
    pub top: u32,
    pub right: u32,
    pub bottom: u32,
    pub rotated: bool,
    pub compressed: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImgFrameMeta {
    pub index: usize,
    pub format: ImgPixelFormat,
    pub compressed: i32,
    pub width: i32,
    pub height: i32,
    pub pixel_offset: usize,
    pub data_size: usize,
    pub key_x: i32,
    pub key_y: i32,
    pub max_width: i32,
    pub max_height: i32,
    pub v5_atlas: Option<Box<V5AtlasSlice>>,
}

impl ImgFrameMeta {
    pub fn is_link(&self) -> bool {
        matches!(self.format, ImgPixelFormat::Link(_))
    }

    pub fn link_target(&self) -> Option<i32> {
        match self.format {
            ImgPixelFormat::Link(target) => Some(target),
            _ => None,
        }
    }
}

/// Decoded 8-bit non-premultiplied RGBA image frame.
#[derive(Clone, Debug)]
pub struct DecodedImage {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
    pub raw_width: u32,
    pub raw_height: u32,
    pub key_x: i32,
    pub key_y: i32,
    pub max_width: u32,
    pub max_height: u32,
    pub format: ImgPixelFormat,
    pub resolved_frame: usize,
}

/// Parsed Neople IMG header, palettes (for V4/V6), and frame index table.
#[derive(Clone, Debug)]
pub struct ImgDocument {
    pub version: ImgVersion,
    pub palettes: Vec<Vec<[u8; 4]>>,
    pub frames: Vec<ImgFrameMeta>,
}

impl ImgDocument {
    /// Parses a Neople IMG blob's header and frame index without decoding pixel data yet.
    pub fn parse(blob: &[u8]) -> Result<Self, String> {
        #[cfg(test)]
        IMG_PARSES.set(IMG_PARSES.get() + 1);
        if blob.len() < 32 {
            return Err("IMG 数据不足 32 字节".into());
        }
        let is_v1_sig = blob.starts_with(b"Neople Image File");
        let is_v2_sig = blob.starts_with(b"Neople Img File");
        if !is_v1_sig && !is_v2_sig {
            return Err("不是有效的 Neople IMG 文件头".into());
        }

        let version_num = read_i32(blob, 24);
        let frame_count_i = read_i32(blob, 28);
        if frame_count_i < 0 || (frame_count_i as usize) > MAX_FRAMES {
            return Err(format!("IMG 帧数异常: {frame_count_i}"));
        }
        let frame_count = frame_count_i as usize;

        if is_v1_sig {
            if version_num != 1 {
                return Err(format!("不支持的 V1 IMG 版本号: {version_num}"));
            }
            let frames = if frame_count == 0 {
                Vec::new()
            } else {
                read_interleaved_v1(blob, frame_count)?
            };
            return Ok(Self {
                version: ImgVersion::V1,
                palettes: Vec::new(),
                frames,
            });
        }

        match version_num {
            2 => {
                let index_len = read_i32(blob, 16);
                let frames = if frame_count == 0 {
                    Vec::new()
                } else {
                    read_indexed(blob, 32, index_len, frame_count, false)?
                };
                Ok(Self {
                    version: ImgVersion::V2,
                    palettes: Vec::new(),
                    frames,
                })
            }
            4 => {
                let index_len = read_i32(blob, 16);
                if frame_count == 0 && blob.len() == 32 {
                    return Ok(Self {
                        version: ImgVersion::V4,
                        palettes: Vec::new(),
                        frames: Vec::new(),
                    });
                }
                if blob.len() < 36 {
                    return Err("V4 IMG 缺少调色板头".into());
                }
                let color_count = read_u32(blob, 32) as usize;
                let pal_bytes = color_count
                    .checked_mul(4)
                    .ok_or_else(|| "V4 调色板大小溢出".to_owned())?;
                if color_count > 65_536 || 36 + pal_bytes > blob.len() {
                    return Err(format!("V4 调色板长度无效: {color_count}"));
                }
                let palette = parse_palette(&blob[36..36 + pal_bytes]);
                let has_palette = !palette.is_empty();
                let index_start = 36 + pal_bytes;
                let frames = if frame_count == 0 {
                    Vec::new()
                } else {
                    read_indexed(blob, index_start, index_len, frame_count, has_palette)?
                };
                Ok(Self {
                    version: ImgVersion::V4,
                    palettes: vec![palette],
                    frames,
                })
            }
            6 => {
                let index_len = read_i32(blob, 16);
                if frame_count == 0 && blob.len() == 32 {
                    return Ok(Self {
                        version: ImgVersion::V6,
                        palettes: Vec::new(),
                        frames: Vec::new(),
                    });
                }
                if blob.len() < 36 {
                    return Err("V6 IMG 缺少调色板数量".into());
                }
                let pal_count = read_u32(blob, 32) as usize;
                if pal_count > 1024 {
                    return Err(format!("V6 调色板数量异常: {pal_count}"));
                }
                let mut pos = 36usize;
                let mut palettes = Vec::with_capacity(pal_count);
                for _ in 0..pal_count {
                    if pos + 4 > blob.len() {
                        return Err("V6 调色板表被截断".into());
                    }
                    let color_count = read_u32(blob, pos) as usize;
                    pos += 4;
                    let pal_bytes = color_count
                        .checked_mul(4)
                        .ok_or_else(|| "V6 调色板大小溢出".to_owned())?;
                    if color_count > 65_536 || pos + pal_bytes > blob.len() {
                        return Err(format!("V6 调色板长度无效: {color_count}"));
                    }
                    palettes.push(parse_palette(&blob[pos..pos + pal_bytes]));
                    pos += pal_bytes;
                }
                let has_palette = palettes.iter().any(|p| !p.is_empty());
                let frames = if frame_count == 0 {
                    Vec::new()
                } else {
                    read_indexed(blob, pos, index_len, frame_count, has_palette)?
                };
                Ok(Self {
                    version: ImgVersion::V6,
                    palettes,
                    frames,
                })
            }
            5 => {
                let index_len = read_i32(blob, 16);
                let (palettes, frames) = parse_v5_or_v7(blob, index_len, frame_count, false)?;
                Ok(Self {
                    version: ImgVersion::V5,
                    palettes,
                    frames,
                })
            }
            7 => {
                let index_len = read_i32(blob, 16);
                let (palettes, frames) = parse_v5_or_v7(blob, index_len, frame_count, true)?;
                Ok(Self {
                    version: ImgVersion::V7,
                    palettes,
                    frames,
                })
            }
            other => Err(format!("不支持的 IMG 版本号: {other}")),
        }
    }

    pub fn frame_count(&self) -> usize {
        self.frames.len()
    }

    /// Heap storage allocated for the directory and all palette tables, not pixels.
    pub(super) fn index_bytes(&self) -> usize {
        self.frames.capacity() * size_of::<ImgFrameMeta>()
            + self.frames.iter().filter(|f| f.v5_atlas.is_some()).count()
                * size_of::<V5AtlasSlice>()
            + self.palettes.capacity() * size_of::<Vec<[u8; 4]>>()
            + self
                .palettes
                .iter()
                .map(|p| p.capacity() * size_of::<[u8; 4]>())
                .sum::<usize>()
    }

    /// Resolves `Link` chains (with cycle detection) and returns the concrete frame metadata.
    pub fn resolve_frame(&self, frame_index: usize) -> Option<&ImgFrameMeta> {
        let mut cur = frame_index;
        for _ in 0..=self.frames.len() {
            let meta = self.frames.get(cur)?;
            let Some(target) = meta.link_target() else {
                return Some(meta);
            };
            cur = usize::try_from(target).ok()?;
        }
        None
    }

    /// Resolve links and check the same tight dimensions for layout and decoding.
    pub(super) fn tight_meta(&self, frame_index: usize) -> Result<&ImgFrameMeta, String> {
        let meta = self
            .resolve_frame(frame_index)
            .ok_or_else(|| format!("帧索引 #{frame_index} 无效或存在循环链接"))?;
        if !valid_dimensions(meta.width, meta.height) || meta.data_size == 0 {
            return Err(format!(
                "帧 #{} 尺寸无效 ({}×{})",
                meta.index, meta.width, meta.height
            ));
        }
        Ok(meta)
    }

    /// Make a compact independent batch input, not a clone of an entire atlas.
    /// Each slot is resolved to a concrete frame, so aliases share payload bytes
    /// and stay usable even when the selected document changes. No RGBA here.
    #[cfg(feature = "gui")]
    pub(crate) fn snapshot_frames(
        &self,
        blob: &[u8],
        indices: &[usize],
        palette: usize,
    ) -> Result<(Self, Vec<u8>), String> {
        let mut frames = Vec::with_capacity(indices.len());
        let mut bytes = Vec::new();
        let mut offsets: std::collections::HashMap<(usize, usize), usize> =
            std::collections::HashMap::new();
        for &index in indices {
            let mut meta = self.tight_meta(index)?.clone();
            let key = (meta.pixel_offset, meta.data_size);
            let payload = blob
                .get(meta.pixel_offset..meta.pixel_offset.saturating_add(meta.data_size))
                .ok_or_else(|| format!("帧 #{index} 像素区间越界"))?;
            meta.pixel_offset = *offsets.entry(key).or_insert_with(|| {
                let offset = bytes.len();
                bytes.extend_from_slice(payload);
                offset
            });
            frames.push(meta);
        }
        let palettes = self
            .palettes
            .get(palette)
            .or_else(|| self.palettes.first())
            .map(|p| p[..p.len().min(256)].to_vec())
            .into_iter()
            .collect();
        Ok((
            Self {
                version: self.version,
                palettes,
                frames,
            },
            bytes,
        ))
    }

    /// Decodes a frame tightly to its own `(width, height)` without padding to `(max_width, max_height)`.
    pub fn decode_frame_tight(
        &self,
        blob: &[u8],
        frame_index: usize,
        palette_index: usize,
    ) -> Result<DecodedImage, String> {
        let meta = self.tight_meta(frame_index)?;
        self.decode_tight_meta(blob, meta, palette_index)
    }

    pub(super) fn decode_tight_meta(
        &self,
        blob: &[u8],
        meta: &ImgFrameMeta,
        palette_index: usize,
    ) -> Result<DecodedImage, String> {
        let palette = self
            .palettes
            .get(palette_index)
            .or_else(|| self.palettes.first());
        let rgba = decode_frame_pixels(blob, meta, palette.map(Vec::as_slice), self.version)?;
        let w = meta.width as u32;
        let h = meta.height as u32;
        let canvas_width = if meta.max_width > 0 {
            meta.max_width
        } else {
            meta.width
        };
        let canvas_height = if meta.max_height > 0 {
            meta.max_height
        } else {
            meta.height
        };
        let (max_w, max_h) = if valid_dimensions(canvas_width, canvas_height) {
            (canvas_width as u32, canvas_height as u32)
        } else {
            match (
                valid_dimensions(canvas_width, meta.height),
                valid_dimensions(meta.width, canvas_height),
            ) {
                (true, false) => (canvas_width as u32, h),
                (false, true) => (w, canvas_height as u32),
                _ => (w, h),
            }
        };
        Ok(DecodedImage {
            width: w,
            height: h,
            rgba,
            raw_width: w,
            raw_height: h,
            key_x: meta.key_x,
            key_y: meta.key_y,
            max_width: max_w,
            max_height: max_h,
            format: meta.format,
            resolved_frame: meta.index,
        })
    }

    /// Decodes a frame composited onto its full `(max_width, max_height)` canvas at `(key_x, key_y)`.
    pub fn decode_frame_canvas(
        &self,
        blob: &[u8],
        frame_index: usize,
        palette_index: usize,
    ) -> Result<DecodedImage, String> {
        let meta = self.tight_meta(frame_index)?;
        let tight = self.decode_tight_meta(blob, meta, palette_index)?;
        // When the on-disk frame omitted canvas bounds (e.g. V1 < 36-byte header),
        // shifting by negative anchor offsets onto a tight `(width, height)` canvas would clip it.
        if (meta.max_width <= 0 && meta.max_height <= 0)
            || (tight.key_x == 0
                && tight.key_y == 0
                && tight.max_width == tight.raw_width
                && tight.max_height == tight.raw_height)
        {
            return Ok(tight);
        }
        let cw = tight.max_width;
        let ch = tight.max_height;
        let total = (cw as usize)
            .checked_mul(ch as usize)
            .and_then(|n| n.checked_mul(4))
            .ok_or_else(|| "画布尺寸溢出".to_owned())?;
        let mut canvas = vec![0u8; total];
        blit_rgba_on_clear(
            &mut RgbaSurfaceMut {
                rgba: &mut canvas,
                width: cw as usize,
                height: ch as usize,
            },
            RgbaSurface {
                rgba: &tight.rgba,
                width: tight.raw_width as usize,
                height: tight.raw_height as usize,
            },
            (tight.key_x, tight.key_y),
            [255; 4],
        );
        Ok(DecodedImage {
            width: cw,
            height: ch,
            rgba: canvas,
            ..tight
        })
    }
}

fn parse_palette(bytes: &[u8]) -> Vec<[u8; 4]> {
    bytes.as_chunks::<4>().0.to_vec()
}

fn resolve_non_atlas_format(
    raw_type: i32,
    compressed: i32,
    has_palette: bool,
) -> Result<ImgPixelFormat, i32> {
    match raw_type {
        // `0x0E` is 8-bit Palette8 ONLY when compressed with zlib (6) or raw-indexed (8)
        // AND the IMG carries a non-empty palette. With `comp == 5` (uncompressed) or an
        // empty palette, `0x0E` stores raw 16-bit ARGB1555 (2 bytes/pixel).
        TYPE_ARGB1555 if has_palette && matches!(compressed, 6 | 8) => Ok(ImgPixelFormat::Palette8),
        TYPE_ARGB1555 => Ok(ImgPixelFormat::Argb1555),
        TYPE_ARGB4444 => Ok(ImgPixelFormat::Argb4444),
        TYPE_ARGB8888 => Ok(ImgPixelFormat::Argb8888),
        TYPE_DXT1 => Ok(ImgPixelFormat::Dxt1),
        TYPE_DXT3 => Ok(ImgPixelFormat::Dxt3),
        TYPE_DXT5 => Ok(ImgPixelFormat::Dxt5),
        TYPE_PALETTE8 => Ok(ImgPixelFormat::Palette8),
        other => Err(other),
    }
}

fn raw_frame_byte_len(format: ImgPixelFormat, width: i32, height: i32) -> Option<usize> {
    if !valid_dimensions(width, height) {
        return None;
    }
    let w = width as usize;
    let h = height as usize;
    match format {
        ImgPixelFormat::Palette8
        | ImgPixelFormat::Argb1555
        | ImgPixelFormat::Argb4444
        | ImgPixelFormat::Argb8888 => w.checked_mul(h)?.checked_mul(bytes_per_pixel(format)),
        ImgPixelFormat::Dxt1 => w.div_ceil(4).checked_mul(h.div_ceil(4))?.checked_mul(8),
        ImgPixelFormat::Dxt3 | ImgPixelFormat::Dxt5 => {
            w.div_ceil(4).checked_mul(h.div_ceil(4))?.checked_mul(16)
        }
        ImgPixelFormat::Link(_) => None,
    }
}

fn resolve_uncompressed_size(
    format: ImgPixelFormat,
    width: i32,
    height: i32,
    declared: i32,
) -> Result<i32, String> {
    let raw_sz = raw_frame_byte_len(format, width, height)
        .filter(|&n| n > 0 && n <= i32::MAX as usize)
        .ok_or_else(|| format!("尺寸或原始大小异常 ({width}×{height})"))?;
    // DDS-backed textures add a 128-byte (or 148-byte DX10) header.
    if declared > 0 {
        let decl = declared as usize;
        if decl == raw_sz + DDS_HEADER_SIZE || decl == raw_sz + DDS_DX10_HEADER_SIZE {
            return Ok(declared);
        }
    }
    // KR S2A5 / V2 quirk: when `compressed == 5`, `size` often writes `w*h*4`;
    // real payload size on disk is `w * h * bytes_per_pixel` (or BC block size).
    Ok(raw_sz as i32)
}

fn read_indexed(
    blob: &[u8],
    index_start: usize,
    index_len_i: i32,
    frame_count: usize,
    has_palette: bool,
) -> Result<Vec<ImgFrameMeta>, String> {
    if index_len_i <= 0 {
        return Err(format!("IMG 索引表长度无效: {index_len_i}"));
    }
    let index_len = index_len_i as usize;
    let pixel_base = index_start
        .checked_add(index_len)
        .ok_or_else(|| "IMG 索引偏移溢出".to_owned())?;
    if pixel_base > blob.len() {
        return Err("IMG 索引表超出文件长度".into());
    }

    let mut frames = Vec::with_capacity(frame_count);
    let mut pos = index_start;
    let mut pixel_cursor = pixel_base;

    for i in 0..frame_count {
        if pos + 4 > pixel_base {
            return Err(format!("IMG 帧 #{i} 表项截断"));
        }
        let raw_type = read_i32(blob, pos);
        if raw_type == TYPE_LINK {
            if pos + LINK_ENTRY_SIZE > pixel_base {
                return Err(format!("IMG 链接帧 #{i} 表项截断"));
            }
            let target = read_i32(blob, pos + 4);
            frames.push(ImgFrameMeta {
                index: i,
                format: ImgPixelFormat::Link(target),
                compressed: 0,
                width: 0,
                height: 0,
                pixel_offset: 0,
                data_size: 0,
                key_x: 0,
                key_y: 0,
                max_width: 0,
                max_height: 0,
                v5_atlas: None,
            });
            pos += LINK_ENTRY_SIZE;
            continue;
        }

        if pos + ENTRY_SIZE > pixel_base {
            return Err(format!("IMG 像素帧 #{i} 表项截断"));
        }
        let compressed = read_i32(blob, pos + 4);
        let format = resolve_non_atlas_format(raw_type, compressed, has_palette)
            .map_err(|other| format!("IMG 帧 #{i} 未知像素格式 0x{other:X}"))?;
        let width = read_i32(blob, pos + 8);
        let height = read_i32(blob, pos + 12);
        let mut size_i = read_i32(blob, pos + 16);
        let key_x = read_i32(blob, pos + 20);
        let key_y = read_i32(blob, pos + 24);
        let max_width = read_i32(blob, pos + 28);
        let max_height = read_i32(blob, pos + 32);

        if compressed == 5 {
            size_i = resolve_uncompressed_size(format, width, height, size_i)
                .map_err(|e| format!("IMG 帧 #{i} {e}"))?;
        } else if compressed == 8 && size_i == 0 {
            size_i = resolve_uncompressed_size(format, width, height, size_i)
                .map_err(|e| format!("IMG 帧 #{i} {e}"))?;
        }

        if size_i < 0 {
            return Err(format!("IMG 帧 #{i} 载荷长度为负: {size_i}"));
        }
        let data_size = size_i as usize;
        if pixel_cursor.saturating_add(data_size) > blob.len() {
            return Err(format!("IMG 帧 #{i} 像素数据超出文件末尾"));
        }

        frames.push(ImgFrameMeta {
            index: i,
            format,
            compressed,
            width,
            height,
            pixel_offset: pixel_cursor,
            data_size,
            key_x,
            key_y,
            max_width,
            max_height,
            v5_atlas: None,
        });
        pos += ENTRY_SIZE;
        pixel_cursor += data_size;
    }

    Ok(frames)
}

fn read_interleaved_v1(blob: &[u8], frame_count: usize) -> Result<Vec<ImgFrameMeta>, String> {
    let mut frames = Vec::with_capacity(frame_count);
    let mut pos = 32usize;

    for i in 0..frame_count {
        if !is_v1_entry_start(blob, pos, frame_count) {
            return Err(format!("V1 IMG 帧 #{i} 偏移 0x{pos:X} 不是合法表项"));
        }
        let raw_type = read_i32(blob, pos);
        if raw_type == TYPE_LINK {
            if pos + LINK_ENTRY_SIZE > blob.len() {
                return Err(format!("V1 IMG 链接帧 #{i} 截断"));
            }
            let target = read_i32(blob, pos + 4);
            frames.push(ImgFrameMeta {
                index: i,
                format: ImgPixelFormat::Link(target),
                compressed: 0,
                width: 0,
                height: 0,
                pixel_offset: 0,
                data_size: 0,
                key_x: 0,
                key_y: 0,
                max_width: 0,
                max_height: 0,
                v5_atlas: None,
            });
            let next_short = pos + LINK_ENTRY_SIZE;
            if next_short == blob.len() || is_v1_entry_start(blob, next_short, frame_count) {
                pos = next_short;
            } else {
                pos = pos.saturating_add(ENTRY_SIZE);
            }
            continue;
        }

        // Oldest V1 frames use compression codes 1/2:
        // - Compact V1 variant: `comp == 1` uses a 20-byte header (`[type, 1, w, h, size]`)
        // - 40jp legacy packs: `comp == 1 | 2` uses a 28-byte header (adds `key_x, key_y`)
        // Disambiguate 20-byte vs 28-byte vs 36-byte for `comp == 1` using EOF / next frame boundaries.
        let raw_comp = if pos + 8 <= blob.len() {
            read_i32(blob, pos + 4)
        } else {
            return Err(format!("V1 IMG 像素帧 #{i} 表项截断"));
        };
        let format = match raw_type {
            TYPE_ARGB1555 => ImgPixelFormat::Argb1555,
            TYPE_ARGB4444 => ImgPixelFormat::Argb4444,
            TYPE_ARGB8888 => ImgPixelFormat::Argb8888,
            other => return Err(format!("V1 IMG 帧 #{i} 未知类型 0x{other:X}")),
        };
        let compressed = match raw_comp {
            1 => 5,
            2 => 6,
            other => other,
        };
        let entry_size = if raw_comp == 1 && pos + 20 <= blob.len() {
            let w = read_i32(blob, pos + 8);
            let h = read_i32(blob, pos + 12);
            if let Some(raw_sz) = raw_frame_byte_len(format, w, h) {
                let is_last = i + 1 == frame_count;
                let exact_eof = |hdr_len: usize| {
                    pos.checked_add(hdr_len).and_then(|p| p.checked_add(raw_sz)) == Some(blob.len())
                };
                if is_last {
                    if exact_eof(28) {
                        28
                    } else if exact_eof(20) {
                        20
                    } else if exact_eof(ENTRY_SIZE) {
                        ENTRY_SIZE
                    } else {
                        28
                    }
                } else {
                    let end_ok = |hdr_len: usize| {
                        pos.checked_add(hdr_len)
                            .and_then(|p| p.checked_add(raw_sz))
                            .is_some_and(|end| {
                                end < blob.len() && is_v1_entry_start(blob, end, frame_count)
                            })
                    };
                    let ok_20 = end_ok(20);
                    let ok_28 = pos + 28 <= blob.len() && end_ok(28);
                    let ok_36 = pos + ENTRY_SIZE <= blob.len() && end_ok(ENTRY_SIZE);
                    let matches_count =
                        usize::from(ok_20) + usize::from(ok_28) + usize::from(ok_36);
                    if matches_count > 1 {
                        // Look ahead one more frame boundary when multiple header sizes look plausible.
                        let lookahead_ok = |hdr_len: usize| -> bool {
                            let end = pos + hdr_len + raw_sz;
                            let next_t = read_i32(blob, end);
                            if next_t == TYPE_LINK {
                                let after = end + LINK_ENTRY_SIZE;
                                return after == blob.len()
                                    || is_v1_entry_start(blob, after, frame_count);
                            }
                            if end + 20 > blob.len() {
                                return false;
                            }
                            let next_c = read_i32(blob, end + 4);
                            let next_fmt = match next_t {
                                TYPE_ARGB1555 => ImgPixelFormat::Argb1555,
                                TYPE_ARGB4444 => ImgPixelFormat::Argb4444,
                                TYPE_ARGB8888 => ImgPixelFormat::Argb8888,
                                _ => return false,
                            };
                            if next_c == 1 {
                                let nw = read_i32(blob, end + 8);
                                let nh = read_i32(blob, end + 12);
                                let Some(nsz) = raw_frame_byte_len(next_fmt, nw, nh) else {
                                    return false;
                                };
                                let after = end.saturating_add(hdr_len).saturating_add(nsz);
                                after == blob.len()
                                    || (after < blob.len()
                                        && is_v1_entry_start(blob, after, frame_count))
                            } else if next_c == 2 || next_c == 6 {
                                let decl = read_i32(blob, end + 16);
                                if decl <= 0 {
                                    return false;
                                }
                                let after =
                                    end.saturating_add(hdr_len).saturating_add(decl as usize);
                                after == blob.len()
                                    || (after < blob.len()
                                        && is_v1_entry_start(blob, after, frame_count))
                            } else {
                                true
                            }
                        };
                        if ok_28 && lookahead_ok(28) && !(ok_20 && lookahead_ok(20)) {
                            28
                        } else if ok_20 && lookahead_ok(20) {
                            20
                        } else if ok_28 && lookahead_ok(28) {
                            28
                        } else if ok_36 && lookahead_ok(ENTRY_SIZE) {
                            ENTRY_SIZE
                        } else if ok_20 {
                            20
                        } else if ok_28 {
                            28
                        } else {
                            ENTRY_SIZE
                        }
                    } else if ok_20 {
                        20
                    } else if ok_36 && !ok_28 {
                        ENTRY_SIZE
                    } else if ok_28 {
                        28
                    } else if ok_36 {
                        ENTRY_SIZE
                    } else {
                        28
                    }
                }
            } else {
                28
            }
        } else if raw_comp == 2 && pos + 28 <= blob.len() {
            let declared = read_i32(blob, pos + 16);
            let valid_at = |hdr_len: usize| {
                if pos + hdr_len >= blob.len() || declared <= 0 {
                    return false;
                }
                let end = pos
                    .saturating_add(hdr_len)
                    .saturating_add(declared as usize);
                blob.get(pos + hdr_len) == Some(&0x78)
                    && end <= blob.len()
                    && (end == blob.len() || is_v1_entry_start(blob, end, frame_count))
            };
            let ok_36 = pos + ENTRY_SIZE <= blob.len() && valid_at(ENTRY_SIZE);
            let ok_28 = valid_at(28);
            if ok_36 && !ok_28 {
                ENTRY_SIZE
            } else if ok_28 {
                28
            } else if ok_36 {
                ENTRY_SIZE
            } else {
                28
            }
        } else {
            ENTRY_SIZE
        };
        if pos + entry_size > blob.len() {
            return Err(format!("V1 IMG 像素帧 #{i} 表项截断"));
        }
        let width = read_i32(blob, pos + 8);
        let height = read_i32(blob, pos + 12);
        let declared = read_i32(blob, pos + 16);
        let (key_x, key_y) = if entry_size >= 28 {
            (read_i32(blob, pos + 20), read_i32(blob, pos + 24))
        } else {
            (0, 0)
        };
        let (max_width, max_height) = if entry_size >= ENTRY_SIZE {
            (read_i32(blob, pos + 28), read_i32(blob, pos + 32))
        } else {
            (0, 0)
        };

        let data_offset = pos + entry_size;
        // As in V2, comp=5 stores w*h*bpp bytes even when the declared size
        // says w*h*4. Testing whether the declared end resembles another entry
        // can skip a frame (or land exactly at EOF before the final frame).
        let data_size = if compressed == 5 {
            if !valid_dimensions(width, height) {
                return Err(format!("V1 IMG 帧 #{i} 尺寸无效 ({width}×{height})"));
            }
            let size = width as usize * height as usize * bytes_per_pixel(format);
            if data_offset.saturating_add(size) > blob.len() {
                return Err(format!("V1 IMG 帧 #{i} 像素数据被截断"));
            }
            size
        } else {
            resolve_v1_data_len(blob, data_offset, format, width, height, declared)?
        };
        frames.push(ImgFrameMeta {
            index: i,
            format,
            compressed,
            width,
            height,
            pixel_offset: data_offset,
            data_size,
            key_x,
            key_y,
            max_width,
            max_height,
            v5_atlas: None,
        });
        pos = data_offset + data_size;
    }

    Ok(frames)
}

fn is_v1_entry_start(blob: &[u8], pos: usize, frame_count: usize) -> bool {
    if pos + 8 > blob.len() {
        return false;
    }
    let raw_type = read_i32(blob, pos);
    let raw_comp = read_i32(blob, pos + 4);
    if raw_type == TYPE_LINK {
        return raw_comp >= 0 && (raw_comp as usize) < frame_count;
    }
    matches!(raw_type, TYPE_ARGB1555 | TYPE_ARGB4444 | TYPE_ARGB8888)
        && matches!(raw_comp, 1 | 2 | 5 | 6)
        && pos + 20 <= blob.len()
        && valid_dimensions(read_i32(blob, pos + 8), read_i32(blob, pos + 12))
}

fn resolve_v1_data_len(
    blob: &[u8],
    data_offset: usize,
    format: ImgPixelFormat,
    width: i32,
    height: i32,
    declared: i32,
) -> Result<usize, String> {
    let raw_expected = if width > 0 && height > 0 {
        (width as i64)
            .checked_mul(height as i64)
            .and_then(|n| n.checked_mul(bytes_per_pixel(format) as i64))
            .filter(|&n| n <= i32::MAX as i64)
            .map(|n| n as usize)
    } else {
        None
    };

    let mut candidates = Vec::with_capacity(2);
    if declared >= 0 {
        candidates.push(declared as usize);
    }
    if let Some(exp) = raw_expected
        && !candidates.contains(&exp)
    {
        candidates.push(exp);
    }

    for cand in &candidates {
        if let Some(next) = data_offset.checked_add(*cand)
            && next <= blob.len()
            && (next == blob.len() || is_v1_entry_start(blob, next, MAX_FRAMES))
        {
            return Ok(*cand);
        }
    }

    if declared >= 0 && data_offset.saturating_add(declared as usize) <= blob.len() {
        return Ok(declared as usize);
    }
    Err("V1 IMG 帧长度超出文件范围".into())
}

#[cfg(test)]
thread_local! {
    pub(crate) static IMG_PARSES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    pub(crate) static RGBA_DECODES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    pub(crate) static PAYLOAD_CHECKS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

impl ImgFrameMeta {
    /// A corrupt payload cannot define an ANI canvas edge. Check the stream with
    /// bounded scratch space, without collecting pixels or converting to RGBA.
    pub(super) fn valid_payload(&self, blob: &[u8]) -> bool {
        #[cfg(test)]
        PAYLOAD_CHECKS.set(PAYLOAD_CHECKS.get() + 1);
        if let Some(&slice) = self.v5_atlas.as_deref() {
            return v5_atlas_payload(blob, self, slice, None).is_ok();
        }
        frame_payload(blob, self, None).is_ok()
    }
}

type V5Parsed = (Vec<Vec<[u8; 4]>>, Vec<ImgFrameMeta>);

fn parse_v7_lut_palettes(
    bytes: &[u8],
    lut_width: usize,
    lut_height: usize,
) -> Result<Vec<Vec<[u8; 4]>>, String> {
    if lut_width == 0 || lut_height == 0 {
        return Ok(Vec::new());
    }
    let px_count = lut_width
        .checked_mul(lut_height)
        .ok_or_else(|| "V7 LUT 尺寸溢出".to_owned())?;
    let mut inflated = Vec::new();
    let effective = if !bytes.starts_with(b"DDS ")
        && (bytes.len() < px_count.saturating_mul(2)
            || (bytes.len() != px_count.saturating_mul(2)
                && bytes.len() != px_count.saturating_mul(4)
                && bytes.first() == Some(&0x78)))
    {
        let max_lut = px_count
            .saturating_mul(4)
            .saturating_add(DDS_DX10_HEADER_SIZE);
        if let Some(len) = inflate_capped(bytes, max_lut, max_lut.max(4096), Some(&mut inflated)) {
            inflated.truncate(len);
            inflated.as_slice()
        } else {
            bytes
        }
    } else {
        bytes
    };
    let has_dds_header = effective.starts_with(b"DDS ");
    let is_bgra = has_dds_header
        && effective.len() >= DDS_HEADER_SIZE
        && read_u32(effective, 92) == 0x00FF_0000
        && read_u32(effective, 100) == 0x0000_00FF;
    let payload = strip_dds_header(effective)?;
    let mut palettes = Vec::with_capacity(lut_height);
    // V7 LUT textures normally use format `0x0E` (D3DFMT_A1R5G5B5, 2 bytes/pixel);
    // also handle 4-byte BGRA/RGBA LUTs if present.
    if payload.len() >= px_count.saturating_mul(4) {
        for row in 0..lut_height {
            let start = row * lut_width * 4;
            let mut pal = parse_palette(&payload[start..start + lut_width * 4]);
            if is_bgra {
                for px in &mut pal {
                    px.swap(0, 2);
                }
            }
            palettes.push(pal);
        }
        Ok(palettes)
    } else if payload.len() >= px_count.saturating_mul(2) {
        for row in 0..lut_height {
            let mut pal = Vec::with_capacity(lut_width);
            let start = row * lut_width * 2;
            for col in 0..lut_width {
                let off = start + col * 2;
                let p = u16::from_le_bytes([payload[off], payload[off + 1]]);
                pal.push([
                    scale5((p >> 10) & 0x1F),
                    scale5((p >> 5) & 0x1F),
                    scale5(p & 0x1F),
                    if (p & 0x8000) != 0 { 255 } else { 0 },
                ]);
            }
            palettes.push(pal);
        }
        Ok(palettes)
    } else {
        Err(format!(
            "V7 LUT 调色板数据不足 ({} < {})",
            payload.len(),
            px_count.saturating_mul(2)
        ))
    }
}

fn parse_v5_or_v7(
    blob: &[u8],
    index_len_i: i32,
    frame_count: usize,
    is_v7: bool,
) -> Result<V5Parsed, String> {
    let ver_tag = if is_v7 { "V7" } else { "V5" };
    if frame_count == 0 && blob.len() == 32 {
        return Ok((Vec::new(), Vec::new()));
    }
    if blob.len() < 44 {
        return Err(format!("{ver_tag} IMG 缺少图集头"));
    }
    if frame_count > 0 && index_len_i <= 0 {
        return Err(format!("{ver_tag} IMG 索引表长度无效: {index_len_i}"));
    }
    if index_len_i < 0 {
        return Err(format!("{ver_tag} IMG 索引表长度无效: {index_len_i}"));
    }
    let index_len = index_len_i as usize;
    let dds_count = read_u32(blob, 32) as usize;
    let _total_size = read_u32(blob, 36);
    let third_field = read_u32(blob, 40) as usize;
    if dds_count > MAX_FRAMES {
        return Err(format!("{ver_tag} IMG 图集数量异常: {dds_count}"));
    }

    let (palettes, dds_table_start) = if is_v7 {
        // V7 optional LUT block: when the flag field is `1`, a 12-byte LUT header
        // (`size, width, height`) + `size` bytes precedes the 28-byte DDS table.
        if third_field == 1 {
            if blob.len() < 56 {
                return Err("V7 IMG 缺少 LUT 调色板头".into());
            }
            let lut_size = read_u32(blob, 44) as usize;
            let lut_w = read_u32(blob, 48) as usize;
            let lut_h = read_u32(blob, 52) as usize;
            let lut_end = 56usize
                .checked_add(lut_size)
                .ok_or_else(|| "V7 LUT 大小溢出".to_owned())?;
            if lut_size > MAX_ATLAS_UNCOMPRESSED_BYTES
                || lut_w > 65_536
                || lut_h > 4096
                || lut_end > blob.len()
            {
                return Err(format!(
                    "V7 LUT 调色板尺寸异常 ({lut_w}×{lut_h}, {lut_size} B)"
                ));
            }
            (
                parse_v7_lut_palettes(&blob[56..lut_end], lut_w, lut_h)?,
                lut_end,
            )
        } else {
            (Vec::new(), 44usize)
        }
    } else {
        let color_count = third_field;
        let pal_bytes = color_count
            .checked_mul(4)
            .ok_or_else(|| "V5 调色板大小溢出".to_owned())?;
        if color_count > 65_536 || 44usize.saturating_add(pal_bytes) > blob.len() {
            return Err(format!("V5 调色板长度无效: {color_count}"));
        }
        let palettes = if color_count > 0 {
            vec![parse_palette(&blob[44..44 + pal_bytes])]
        } else {
            Vec::new()
        };
        (palettes, 44 + pal_bytes)
    };

    if frame_count == 0 {
        return Ok((palettes, Vec::new()));
    }

    let dds_table_bytes = dds_count
        .checked_mul(V5_DDS_RECORD_SIZE)
        .ok_or_else(|| format!("{ver_tag} 图集表大小溢出"))?;
    let frame_table_start = dds_table_start
        .checked_add(dds_table_bytes)
        .ok_or_else(|| format!("{ver_tag} 帧表偏移溢出"))?;
    let data_start = frame_table_start
        .checked_add(index_len)
        .ok_or_else(|| format!("{ver_tag} 像素偏移溢出"))?;
    if data_start > blob.len() {
        return Err(format!("{ver_tag} IMG 图集或帧索引表超出文件长度"));
    }

    struct V5DdsMeta {
        format: ImgPixelFormat,
        id: u32,
        offset: usize,
        stored_size: usize,
        uncomp_size: usize,
        compressed: bool,
        width: u32,
        height: u32,
    }

    let mut dds_table = Vec::with_capacity(dds_count);
    let mut cursor = data_start;
    for d in 0..dds_count {
        let off = dds_table_start + d * V5_DDS_RECORD_SIZE;
        let _ver = read_u32(blob, off);
        let fmt_code = read_i32(blob, off + 4);
        let id = read_u32(blob, off + 8);
        let comp_size = read_u32(blob, off + 12) as usize;
        let uncomp_size = read_u32(blob, off + 16) as usize;
        let width = read_u32(blob, off + 20);
        let height = read_u32(blob, off + 24);
        // Atlas texture pixel format code.
        let format = match fmt_code {
            TYPE_ARGB1555 => ImgPixelFormat::Argb1555,
            TYPE_ARGB4444 => ImgPixelFormat::Argb4444,
            TYPE_ARGB8888 => ImgPixelFormat::Argb8888,
            TYPE_DXT1_ALT0 | TYPE_DXT1 | TYPE_DXT1_ALT1 | TYPE_DXT1_ALT2 => ImgPixelFormat::Dxt1,
            TYPE_DXT3 => ImgPixelFormat::Dxt3,
            TYPE_DXT5 => ImgPixelFormat::Dxt5,
            TYPE_PALETTE8 => ImgPixelFormat::Palette8,
            other => return Err(format!("{ver_tag} 图集 #{d} 未知像素格式 0x{other:X}")),
        };
        if width == 0
            || height == 0
            || width > MAX_ATLAS_DIM
            || height > MAX_ATLAS_DIM
            || uncomp_size == 0
            || uncomp_size > MAX_ATLAS_UNCOMPRESSED_BYTES
        {
            return Err(format!(
                "{ver_tag} 图集 #{d} 尺寸或解压大小异常 ({width}×{height}, {uncomp_size} B)"
            ));
        }
        // When `comp_size == 0`, the atlas is stored uncompressed with length `uncomp_size`.
        let compressed = comp_size != 0;
        let stored_size = if compressed { comp_size } else { uncomp_size };
        let next = cursor
            .checked_add(stored_size)
            .ok_or_else(|| format!("{ver_tag} 图集 #{d} 偏移溢出"))?;
        if next > blob.len() {
            return Err(format!("{ver_tag} 图集 #{d} 载荷超出文件末尾"));
        }
        dds_table.push(V5DdsMeta {
            format,
            id,
            offset: cursor,
            stored_size,
            uncomp_size,
            compressed,
            width,
            height,
        });
        cursor = next;
    }

    let mut frames = Vec::with_capacity(frame_count);
    let mut pos = frame_table_start;
    let has_palette = palettes.iter().any(|p| !p.is_empty());
    let mut atlas_ids = None;

    for i in 0..frame_count {
        if pos + 4 > data_start {
            return Err(format!("{ver_tag} 帧 #{i} 表项截断"));
        }
        let raw_type = read_i32(blob, pos);
        if raw_type == TYPE_LINK {
            if pos + LINK_ENTRY_SIZE > data_start {
                return Err(format!("{ver_tag} 链接帧 #{i} 表项截断"));
            }
            let target = read_i32(blob, pos + 4);
            frames.push(ImgFrameMeta {
                index: i,
                format: ImgPixelFormat::Link(target),
                compressed: 0,
                width: 0,
                height: 0,
                pixel_offset: 0,
                data_size: 0,
                key_x: 0,
                key_y: 0,
                max_width: 0,
                max_height: 0,
                v5_atlas: None,
            });
            pos += LINK_ENTRY_SIZE;
            continue;
        }

        if pos + ENTRY_SIZE > data_start {
            return Err(format!("{ver_tag} 像素帧 #{i} 表项截断"));
        }
        let compressed = read_i32(blob, pos + 4);
        let width = read_i32(blob, pos + 8);
        let height = read_i32(blob, pos + 12);
        let mut size_i = read_i32(blob, pos + 16);
        let key_x = read_i32(blob, pos + 20);
        let key_y = read_i32(blob, pos + 24);
        let max_width = read_i32(blob, pos + 28);
        let max_height = read_i32(blob, pos + 32);

        if compressed == 7 {
            if pos + V5_ATLAS_ENTRY_SIZE > data_start {
                return Err(format!("{ver_tag} 图集帧 #{i} 64 字节表项截断"));
            }
            let dds_idx = read_i32(blob, pos + 40);
            let left = read_i32(blob, pos + 44);
            let top = read_i32(blob, pos + 48);
            let right = read_i32(blob, pos + 52);
            let bottom = read_i32(blob, pos + 56);
            let rotated = read_i32(blob, pos + 60) != 0;
            pos += V5_ATLAS_ENTRY_SIZE;

            let dds = usize::try_from(dds_idx)
                .ok()
                .and_then(|idx| {
                    let slot = dds_table.get(idx);
                    // V5 frames address the atlas table in storage order. The
                    // record IDs can be permuted independently of that order.
                    if slot.is_some_and(|entry| !is_v7 || entry.id == idx as u32) {
                        return slot;
                    }
                    let ids = atlas_ids.get_or_insert_with(|| {
                        dds_table
                            .iter()
                            .rev()
                            .map(|entry| (entry.id, entry))
                            .collect::<rustc_hash::FxHashMap<_, _>>()
                    });
                    ids.get(&(idx as u32)).copied().or(slot)
                })
                .ok_or_else(|| format!("{ver_tag} 帧 #{i} 引用了不存在的图集 #{dds_idx}"))?;

            if left < 0
                || top < 0
                || right <= left
                || bottom <= top
                || (right as u32) > dds.width
                || (bottom as u32) > dds.height
            {
                return Err(format!(
                    "{ver_tag} 帧 #{i} 图集裁剪矩形越界 ({left},{top})..({right},{bottom}) in {}×{}",
                    dds.width, dds.height
                ));
            }
            frames.push(ImgFrameMeta {
                index: i,
                format: dds.format,
                compressed,
                width,
                height,
                pixel_offset: dds.offset,
                data_size: dds.stored_size,
                key_x,
                key_y,
                max_width,
                max_height,
                v5_atlas: Some(Box::new(V5AtlasSlice {
                    atlas_width: dds.width,
                    atlas_height: dds.height,
                    uncomp_size: dds.uncomp_size,
                    left: left as u32,
                    top: top as u32,
                    right: right as u32,
                    bottom: bottom as u32,
                    rotated,
                    compressed: dds.compressed,
                })),
            });
            continue;
        }

        let format = resolve_non_atlas_format(raw_type, compressed, has_palette)
            .map_err(|other| format!("{ver_tag} 独立帧 #{i} 未知像素格式 0x{other:X}"))?;
        if compressed == 5 {
            size_i = resolve_uncompressed_size(format, width, height, size_i)
                .map_err(|e| format!("{ver_tag} 独立帧 #{i} {e}"))?;
        } else if compressed == 8 && size_i == 0 {
            size_i = resolve_uncompressed_size(format, width, height, size_i)
                .map_err(|e| format!("{ver_tag} 独立帧 #{i} {e}"))?;
        }
        if size_i < 0 {
            return Err(format!("{ver_tag} 独立帧 #{i} 载荷长度为负: {size_i}"));
        }
        let data_size = size_i as usize;
        let next = cursor
            .checked_add(data_size)
            .ok_or_else(|| format!("{ver_tag} 独立帧 #{i} 偏移溢出"))?;
        if next > blob.len() {
            return Err(format!("{ver_tag} 独立帧 #{i} 像素数据超出文件末尾"));
        }
        frames.push(ImgFrameMeta {
            index: i,
            format,
            compressed,
            width,
            height,
            pixel_offset: cursor,
            data_size,
            key_x,
            key_y,
            max_width,
            max_height,
            v5_atlas: None,
        });
        pos += ENTRY_SIZE;
        cursor = next;
    }

    Ok((palettes, frames))
}

fn v5_atlas_required_bytes(meta: &ImgFrameMeta, slice: V5AtlasSlice) -> Option<usize> {
    let atlas_w = slice.atlas_width as usize;
    let atlas_h = slice.atlas_height as usize;
    match meta.format {
        ImgPixelFormat::Dxt1 | ImgPixelFormat::Dxt3 | ImgPixelFormat::Dxt5 => {
            let block_bytes = if meta.format == ImgPixelFormat::Dxt1 {
                8usize
            } else {
                16usize
            };
            atlas_w
                .div_ceil(4)
                .checked_mul(atlas_h.div_ceil(4))?
                .checked_mul(block_bytes)
        }
        _ => atlas_w
            .checked_mul(atlas_h)?
            .checked_mul(bytes_per_pixel(meta.format)),
    }
}

fn validate_v5_atlas_bytes(
    atlas: &[u8],
    meta: &ImgFrameMeta,
    slice: V5AtlasSlice,
) -> Result<(), String> {
    let payload = strip_dds_header(atlas)?;
    let need = v5_atlas_required_bytes(meta, slice).ok_or_else(|| "V5 图集尺寸溢出".to_owned())?;
    if payload.len() < need {
        return Err(format!("V5 图集像素数据不足 ({} < {need})", payload.len()));
    }
    Ok(())
}

enum AtlasBytes<'a> {
    Borrowed(&'a [u8]),
    Cached(Arc<[u8]>),
}

impl AsRef<[u8]> for AtlasBytes<'_> {
    fn as_ref(&self) -> &[u8] {
        match self {
            Self::Borrowed(slice) => slice,
            Self::Cached(arc) => arc,
        }
    }
}

fn v5_atlas_load<'a>(
    blob: &'a [u8],
    meta: &ImgFrameMeta,
    slice: V5AtlasSlice,
) -> Result<AtlasBytes<'a>, String> {
    let end = meta
        .pixel_offset
        .checked_add(meta.data_size)
        .ok_or_else(|| "V5 图集偏移溢出".to_owned())?;
    if end > blob.len() {
        return Err("V5 图集像素区间越界".into());
    }
    let raw = &blob[meta.pixel_offset..end];
    if (!slice.compressed || raw.starts_with(b"DDS ")) && raw.len() >= slice.uncomp_size {
        validate_v5_atlas_bytes(raw, meta, slice)?;
        return Ok(AtlasBytes::Borrowed(raw));
    }
    let cache_key = AtlasCacheKey::from_raw(raw, slice.uncomp_size);
    if let Some(cached) = v5_atlas_cache_get(cache_key) {
        validate_v5_atlas_bytes(&cached, meta, slice)?;
        return Ok(AtlasBytes::Cached(cached));
    }
    let cap = MAX_ATLAS_UNCOMPRESSED_BYTES.min(
        slice
            .uncomp_size
            .saturating_mul(2)
            .saturating_add(256)
            .max(4096),
    );
    let mut inflated = Vec::new();
    let len = inflate_capped(raw, slice.uncomp_size, cap, Some(&mut inflated))
        .ok_or_else(|| "V5 图集 zlib 解压失败或超过安全上限".to_owned())?;
    if len < slice.uncomp_size {
        return Err(format!(
            "V5 图集解压后长度不足 ({len} < {})",
            slice.uncomp_size
        ));
    }
    validate_v5_atlas_bytes(&inflated, meta, slice)?;
    let arc: Arc<[u8]> = Arc::from(inflated);
    v5_atlas_cache_put(cache_key, Arc::clone(&arc));
    Ok(AtlasBytes::Cached(arc))
}

fn v5_atlas_payload<'a>(
    blob: &'a [u8],
    meta: &ImgFrameMeta,
    slice: V5AtlasSlice,
    _output: Option<&mut Vec<u8>>,
) -> Result<Option<&'a [u8]>, String> {
    match v5_atlas_load(blob, meta, slice)? {
        AtlasBytes::Borrowed(raw) => Ok(Some(raw)),
        AtlasBytes::Cached(_) => Ok(None),
    }
}

// Return the borrowed raw slice, or None for data inflated into the optional sink.
fn frame_payload<'a>(
    blob: &'a [u8],
    meta: &ImgFrameMeta,
    mut output: Option<&mut Vec<u8>>,
) -> Result<Option<&'a [u8]>, String> {
    let end = meta
        .pixel_offset
        .checked_add(meta.data_size)
        .ok_or_else(|| "IMG 像素偏移溢出".to_owned())?;
    if end > blob.len() {
        return Err("IMG 像素区间越界".into());
    }
    let raw = &blob[meta.pixel_offset..end];

    let expected = raw_frame_byte_len(meta.format, meta.width, meta.height)
        .ok_or_else(|| "IMG 像素大小溢出".to_owned())?;
    let max_cap = MAX_FRAME_PIXELS * 4 + 512;
    let inflate_cap = max_cap.min(expected.saturating_mul(2).saturating_add(512).max(4096));

    if matches!(meta.compressed, 5 | 8) {
        let hdr_len = dds_header_len(raw)?;
        if raw.len() < hdr_len.saturating_add(expected) {
            return Err("IMG 未压缩帧长度不足".into());
        }
        return Ok(Some(raw));
    }
    if meta.compressed == 6 {
        // Standalone DDS-wrapped frames of any pixel format may carry a 128/148-byte DDS header.
        let retain = expected.saturating_add(DDS_DX10_HEADER_SIZE);
        let (len, hdr_len) = if let Some(out) = output.as_deref_mut() {
            let len = inflate_capped(raw, retain, inflate_cap, Some(out))
                .ok_or_else(|| "IMG zlib 解压失败或超过安全上限".to_owned())?;
            if len < out.len() {
                out.truncate(len);
            }
            let hdr_len = dds_header_len(out)?;
            (len, hdr_len)
        } else {
            let mut peek = Vec::new();
            let len = inflate_capped(raw, DDS_DX10_HEADER_SIZE, inflate_cap, Some(&mut peek))
                .ok_or_else(|| "IMG zlib 解压失败或超过安全上限".to_owned())?;
            peek.truncate(len.min(DDS_DX10_HEADER_SIZE));
            let hdr_len = dds_header_len(&peek)?;
            (len, hdr_len)
        };
        let required = hdr_len.saturating_add(expected);
        if len < required {
            return Err(format!("IMG 解压后长度不足 ({len} < {required})"));
        }
        return Ok(None);
    }
    // Legacy V1: try zlib when the sizes differ, then fall back to raw data.
    if raw.len() != expected {
        let retain = expected.saturating_add(DDS_DX10_HEADER_SIZE);
        let inflated_ok = if let Some(out) = output {
            if let Some(len) = inflate_capped(raw, retain, inflate_cap, Some(out)) {
                if len < out.len() {
                    out.truncate(len);
                }
                dds_header_len(out).is_ok_and(|hdr_len| len >= hdr_len.saturating_add(expected))
            } else {
                false
            }
        } else {
            let mut peek = Vec::new();
            if let Some(len) =
                inflate_capped(raw, DDS_DX10_HEADER_SIZE, inflate_cap, Some(&mut peek))
            {
                peek.truncate(len.min(DDS_DX10_HEADER_SIZE));
                dds_header_len(&peek).is_ok_and(|hdr_len| len >= hdr_len.saturating_add(expected))
            } else {
                false
            }
        };
        if inflated_ok {
            return Ok(None);
        }
    }
    if let Ok(hdr_len) = dds_header_len(raw)
        && raw.len() >= hdr_len.saturating_add(expected)
    {
        Ok(Some(raw))
    } else {
        Err("IMG 帧数据既不是有效 zlib 流，也短于原始像素长度".into())
    }
}

fn dds_header_len(bytes: &[u8]) -> Result<usize, String> {
    if !bytes.starts_with(b"DDS ") {
        return Ok(0);
    }
    if bytes.len() < DDS_HEADER_SIZE {
        return Err("DDS 头部不足 128 字节".into());
    }
    if &bytes[84..88] == b"DX10" {
        if bytes.len() < DDS_DX10_HEADER_SIZE {
            return Err("DDS DX10 扩展头部不足 148 字节".into());
        }
        return Ok(DDS_DX10_HEADER_SIZE);
    }
    Ok(DDS_HEADER_SIZE)
}

fn strip_dds_header(bytes: &[u8]) -> Result<&[u8], String> {
    let hdr_len = dds_header_len(bytes)?;
    Ok(&bytes[hdr_len..])
}

pub(super) fn decode_frame_pixels(
    blob: &[u8],
    meta: &ImgFrameMeta,
    palette: Option<&[[u8; 4]]>,
    version: ImgVersion,
) -> Result<Vec<u8>, String> {
    if !valid_dimensions(meta.width, meta.height) {
        return Err(format!("IMG 帧尺寸异常 ({}×{})", meta.width, meta.height));
    }
    if let Some(&slice) = meta.v5_atlas.as_deref() {
        let atlas = v5_atlas_load(blob, meta, slice)?;
        #[cfg(test)]
        RGBA_DECODES.set(RGBA_DECODES.get() + 1);
        return decode_v5_atlas_slice(atlas.as_ref(), meta, slice, palette);
    }
    let mut inflated = Vec::new();
    let raw = match frame_payload(blob, meta, Some(&mut inflated)) {
        Ok(raw) => raw,
        Err(err) => {
            // Empty 1×1 frames can contain a short dummy stub. Some avatar
            // masks use arbitrary stub bytes and place the pixel at the right
            // canvas edge, where it cannot contribute to the image.
            let off_canvas_mask = version == ImgVersion::V4
                && matches!(
                    meta.format,
                    ImgPixelFormat::Argb1555 | ImgPixelFormat::Palette8
                )
                && meta.key_x == meta.max_width
                && meta.max_width > 0
                && meta.key_y == 0
                && meta.max_height > 0;
            if meta.width == 1
                && meta.height == 1
                && meta.compressed == 6
                && meta.data_size == 4
                && blob
                    .get(meta.pixel_offset..meta.pixel_offset.saturating_add(4))
                    .is_some_and(|stub| {
                        off_canvas_mask || stub == [0, 0, 0, 0] || stub.starts_with(&[0x78, 0x9C])
                    })
            {
                return Ok(vec![0, 0, 0, 0]);
            }
            return Err(err);
        }
    };
    let payload = strip_dds_header(raw.unwrap_or(&inflated))?;
    let expected = raw_frame_byte_len(meta.format, meta.width, meta.height)
        .ok_or_else(|| "IMG 像素大小溢出".to_owned())?;
    if payload.len() < expected {
        return Err(format!("IMG 像素数据不足 ({} < {expected})", payload.len()));
    }
    let (w, h) = (meta.width as usize, meta.height as usize);
    #[cfg(test)]
    RGBA_DECODES.set(RGBA_DECODES.get() + 1);
    match meta.format {
        ImgPixelFormat::Argb1555 => Ok(decode_argb1555(payload, w, h)),
        ImgPixelFormat::Argb4444 => Ok(decode_argb4444(payload, w, h)),
        ImgPixelFormat::Argb8888 => {
            // Reuse inflated buffer when no DDS header was stripped.
            let mut rgba = if raw.is_none() && payload.len() == inflated.len() {
                inflated.truncate(w * h * 4);
                inflated
            } else {
                payload[..w * h * 4].to_vec()
            };
            for px in rgba.as_chunks_mut::<4>().0 {
                px.swap(0, 2);
            }
            Ok(rgba)
        }
        ImgPixelFormat::Palette8 => {
            if let Some(pal) = palette.filter(|p| !p.is_empty()) {
                Ok(decode_palette8(payload, w, h, pal))
            } else {
                // `0x17` (`D3DFMT_A8`) without a palette is an 8-bit alpha mask.
                Ok(decode_alpha8(payload, w, h))
            }
        }
        ImgPixelFormat::Dxt1 | ImgPixelFormat::Dxt3 | ImgPixelFormat::Dxt5 => {
            decode_standalone_dxt(payload, meta.format, w, h)
        }
        ImgPixelFormat::Link(_) => Err("无法直接解码 Link 帧".into()),
    }
}

fn inflate_capped(
    raw: &[u8],
    expected: usize,
    max_bytes: usize,
    output: Option<&mut Vec<u8>>,
) -> Option<usize> {
    let mut dec = ZlibDecoder::new(raw);
    let mut len = 0;
    if let Some(out) = output {
        if expected > max_bytes {
            return None;
        }
        out.resize(expected, 0);
        while len < expected {
            let n = dec.read(&mut out[len..]).ok()?;
            if n == 0 {
                return Some(len);
            }
            len += n;
        }
    }
    // Validate the whole stream, including checksums and legacy padding. Layout
    // checks also use this path, without allocating a full decoded frame.
    let mut chunk = [0u8; 8192];
    loop {
        let n = dec.read(&mut chunk).ok()?;
        if n == 0 {
            return Some(len);
        }
        len += n;
        if len > max_bytes {
            return None;
        }
    }
}

const fn bytes_per_pixel(fmt: ImgPixelFormat) -> usize {
    match fmt {
        ImgPixelFormat::Palette8 => 1,
        ImgPixelFormat::Argb1555 | ImgPixelFormat::Argb4444 => 2,
        ImgPixelFormat::Argb8888 => 4,
        ImgPixelFormat::Dxt1 | ImgPixelFormat::Dxt3 | ImgPixelFormat::Dxt5 => 0,
        ImgPixelFormat::Link(_) => 0,
    }
}

fn decode_v5_atlas_slice(
    atlas_bytes: &[u8],
    meta: &ImgFrameMeta,
    slice: V5AtlasSlice,
    palette: Option<&[[u8; 4]]>,
) -> Result<Vec<u8>, String> {
    let payload = strip_dds_header(atlas_bytes)?;
    let dst_w = meta.width as usize;
    let dst_h = meta.height as usize;
    let mut out = vec![0u8; dst_w * dst_h * 4];
    let left = slice.left as usize;
    let top = slice.top as usize;
    let right = slice.right as usize;
    let bottom = slice.bottom as usize;
    let atlas_w = slice.atlas_width as usize;
    let atlas_h = slice.atlas_height as usize;

    match meta.format {
        ImgPixelFormat::Dxt1 | ImgPixelFormat::Dxt3 | ImgPixelFormat::Dxt5 => {
            let block_bytes = if meta.format == ImgPixelFormat::Dxt1 {
                8usize
            } else {
                16usize
            };
            let blocks_x = atlas_w.div_ceil(4);
            let blocks_y = atlas_h.div_ceil(4);
            let need = blocks_x
                .checked_mul(blocks_y)
                .and_then(|n| n.checked_mul(block_bytes))
                .ok_or_else(|| "V5 DXT 图集块数量溢出".to_owned())?;
            if payload.len() < need {
                return Err(format!("V5 DXT 图集数据不足 ({} < {need})", payload.len()));
            }
            let bx0 = left / 4;
            let bx1 = right.div_ceil(4).min(blocks_x);
            let by0 = top / 4;
            let by1 = bottom.div_ceil(4).min(blocks_y);
            let mut block_rgba = [[0u8; 4]; 16];
            for by in by0..by1 {
                for bx in bx0..bx1 {
                    let off = (by * blocks_x + bx) * block_bytes;
                    let blk = &payload[off..off + block_bytes];
                    match meta.format {
                        ImgPixelFormat::Dxt1 => decode_bc1_block(blk, &mut block_rgba),
                        ImgPixelFormat::Dxt3 => decode_bc2_block(blk, &mut block_rgba),
                        ImgPixelFormat::Dxt5 => decode_bc3_block(blk, &mut block_rgba),
                        _ => unreachable!(),
                    }
                    for py in 0..4 {
                        let ay = by * 4 + py;
                        if ay < top || ay >= bottom {
                            continue;
                        }
                        for px in 0..4 {
                            let ax = bx * 4 + px;
                            if ax < left || ax >= right {
                                continue;
                            }
                            let (dx, dy) = if slice.rotated {
                                (ay - top, (right - 1) - ax)
                            } else {
                                (ax - left, ay - top)
                            };
                            if dx < dst_w && dy < dst_h {
                                let di = (dy * dst_w + dx) * 4;
                                out[di..di + 4].copy_from_slice(&block_rgba[py * 4 + px]);
                            }
                        }
                    }
                }
            }
            Ok(out)
        }
        ImgPixelFormat::Argb1555
        | ImgPixelFormat::Argb4444
        | ImgPixelFormat::Argb8888
        | ImgPixelFormat::Palette8 => {
            let bpp = bytes_per_pixel(meta.format);
            let need = atlas_w
                .checked_mul(atlas_h)
                .and_then(|n| n.checked_mul(bpp))
                .ok_or_else(|| "V5 原始图集大小溢出".to_owned())?;
            if payload.len() < need {
                return Err(format!("V5 原始图集数据不足 ({} < {need})", payload.len()));
            }
            let pal = if meta.format == ImgPixelFormat::Palette8 {
                palette.filter(|p| !p.is_empty())
            } else {
                None
            };
            for dy in 0..dst_h {
                for dx in 0..dst_w {
                    let (ax, ay) = if slice.rotated {
                        let Some(ax) = (right - 1).checked_sub(dy) else {
                            continue;
                        };
                        (ax, top + dx)
                    } else {
                        (left + dx, top + dy)
                    };
                    if ax < left || ax >= right || ay < top || ay >= bottom {
                        continue;
                    }
                    let si = (ay * atlas_w + ax) * bpp;
                    let rgba = match meta.format {
                        ImgPixelFormat::Argb1555 => {
                            let p = u16::from_le_bytes([payload[si], payload[si + 1]]);
                            [
                                scale5((p >> 10) & 0x1F),
                                scale5((p >> 5) & 0x1F),
                                scale5(p & 0x1F),
                                if (p & 0x8000) != 0 { 255 } else { 0 },
                            ]
                        }
                        ImgPixelFormat::Argb4444 => {
                            let p = u16::from_le_bytes([payload[si], payload[si + 1]]);
                            [
                                (((p >> 8) & 0xF) * 17) as u8,
                                (((p >> 4) & 0xF) * 17) as u8,
                                ((p & 0xF) * 17) as u8,
                                (((p >> 12) & 0xF) * 17) as u8,
                            ]
                        }
                        ImgPixelFormat::Argb8888 => [
                            payload[si + 2],
                            payload[si + 1],
                            payload[si],
                            payload[si + 3],
                        ],
                        ImgPixelFormat::Palette8 => match pal {
                            Some(p) => p.get(payload[si] as usize).copied().unwrap_or([0, 0, 0, 0]),
                            None => [255, 255, 255, payload[si]],
                        },
                        _ => unreachable!(),
                    };
                    let di = (dy * dst_w + dx) * 4;
                    out[di..di + 4].copy_from_slice(&rgba);
                }
            }
            Ok(out)
        }
        ImgPixelFormat::Link(_) => Err("无法直接解码 Link 帧".into()),
    }
}

#[inline]
const fn unpack_rgb565(c: u16) -> [u8; 3] {
    let r = (((c >> 11) & 0x1F) as u32 * 255 / 31) as u8;
    let g = (((c >> 5) & 0x3F) as u32 * 255 / 63) as u8;
    let b = ((c & 0x1F) as u32 * 255 / 31) as u8;
    [r, g, b]
}

#[inline]
const fn lerp_rgb_2_1(a: [u8; 3], b: [u8; 3]) -> [u8; 3] {
    [
        ((2 * a[0] as u16 + b[0] as u16 + 1) / 3) as u8,
        ((2 * a[1] as u16 + b[1] as u16 + 1) / 3) as u8,
        ((2 * a[2] as u16 + b[2] as u16 + 1) / 3) as u8,
    ]
}

fn decode_bc1_block(blk: &[u8], out: &mut [[u8; 4]; 16]) {
    let c0 = u16::from_le_bytes([blk[0], blk[1]]);
    let c1 = u16::from_le_bytes([blk[2], blk[3]]);
    let bits = u32::from_le_bytes([blk[4], blk[5], blk[6], blk[7]]);
    let rgb0 = unpack_rgb565(c0);
    let rgb1 = unpack_rgb565(c1);
    let palette: [[u8; 4]; 4] = if c0 > c1 {
        let rgb2 = lerp_rgb_2_1(rgb0, rgb1);
        let rgb3 = lerp_rgb_2_1(rgb1, rgb0);
        [
            [rgb0[0], rgb0[1], rgb0[2], 255],
            [rgb1[0], rgb1[1], rgb1[2], 255],
            [rgb2[0], rgb2[1], rgb2[2], 255],
            [rgb3[0], rgb3[1], rgb3[2], 255],
        ]
    } else {
        let rgb2 = [
            ((rgb0[0] as u16 + rgb1[0] as u16) / 2) as u8,
            ((rgb0[1] as u16 + rgb1[1] as u16) / 2) as u8,
            ((rgb0[2] as u16 + rgb1[2] as u16) / 2) as u8,
        ];
        [
            [rgb0[0], rgb0[1], rgb0[2], 255],
            [rgb1[0], rgb1[1], rgb1[2], 255],
            [rgb2[0], rgb2[1], rgb2[2], 255],
            [0, 0, 0, 0],
        ]
    };
    for (k, px) in out.iter_mut().enumerate() {
        *px = palette[((bits >> (k * 2)) & 3) as usize];
    }
}

fn decode_bc_color4(blk: &[u8]) -> [[u8; 3]; 4] {
    let c0 = u16::from_le_bytes([blk[0], blk[1]]);
    let c1 = u16::from_le_bytes([blk[2], blk[3]]);
    let rgb0 = unpack_rgb565(c0);
    let rgb1 = unpack_rgb565(c1);
    [
        rgb0,
        rgb1,
        lerp_rgb_2_1(rgb0, rgb1),
        lerp_rgb_2_1(rgb1, rgb0),
    ]
}

fn decode_bc2_block(blk: &[u8], out: &mut [[u8; 4]; 16]) {
    let alpha_bits = u64::from_le_bytes(blk[0..8].try_into().unwrap());
    let palette = decode_bc_color4(&blk[8..16]);
    let color_bits = u32::from_le_bytes([blk[12], blk[13], blk[14], blk[15]]);
    for (k, px) in out.iter_mut().enumerate() {
        let rgb = palette[((color_bits >> (k * 2)) & 3) as usize];
        let a = (((alpha_bits >> (k * 4)) & 0xF) as u8) * 17;
        *px = [rgb[0], rgb[1], rgb[2], a];
    }
}

fn decode_bc3_block(blk: &[u8], out: &mut [[u8; 4]; 16]) {
    let a0 = blk[0];
    let a1 = blk[1];
    let mut alphas = [0u8; 8];
    alphas[0] = a0;
    alphas[1] = a1;
    if a0 > a1 {
        for j in 1..=6usize {
            alphas[j + 1] = (((7 - j) as u16 * a0 as u16 + j as u16 * a1 as u16 + 3) / 7) as u8;
        }
    } else {
        for j in 1..=4usize {
            alphas[j + 1] = (((5 - j) as u16 * a0 as u16 + j as u16 * a1 as u16 + 2) / 5) as u8;
        }
        alphas[6] = 0;
        alphas[7] = 255;
    }
    let a_bits = u64::from_le_bytes([blk[2], blk[3], blk[4], blk[5], blk[6], blk[7], 0, 0]);
    let palette = decode_bc_color4(&blk[8..16]);
    let color_bits = u32::from_le_bytes([blk[12], blk[13], blk[14], blk[15]]);
    for (k, px) in out.iter_mut().enumerate() {
        let rgb = palette[((color_bits >> (k * 2)) & 3) as usize];
        let a = alphas[((a_bits >> (k * 3)) & 7) as usize];
        *px = [rgb[0], rgb[1], rgb[2], a];
    }
}

fn decode_argb1555(src: &[u8], width: usize, height: usize) -> Vec<u8> {
    let count = width * height;
    let mut out = vec![0u8; count * 4];
    for (&bytes, pixel) in src
        .as_chunks::<2>()
        .0
        .iter()
        .zip(out.as_chunks_mut::<4>().0)
    {
        let p = u16::from_le_bytes(bytes);
        pixel[0] = scale5((p >> 10) & 0x1F);
        pixel[1] = scale5((p >> 5) & 0x1F);
        pixel[2] = scale5(p & 0x1F);
        pixel[3] = if (p & 0x8000) != 0 { 255 } else { 0 };
    }
    out
}

fn decode_argb4444(src: &[u8], width: usize, height: usize) -> Vec<u8> {
    let count = width * height;
    let mut out = vec![0u8; count * 4];
    for (&bytes, pixel) in src
        .as_chunks::<2>()
        .0
        .iter()
        .zip(out.as_chunks_mut::<4>().0)
    {
        let p = u16::from_le_bytes(bytes);
        pixel[0] = (((p >> 8) & 0xF) * 17) as u8;
        pixel[1] = (((p >> 4) & 0xF) * 17) as u8;
        pixel[2] = ((p & 0xF) * 17) as u8;
        pixel[3] = (((p >> 12) & 0xF) * 17) as u8;
    }
    out
}

fn decode_standalone_dxt(
    payload: &[u8],
    format: ImgPixelFormat,
    width: usize,
    height: usize,
) -> Result<Vec<u8>, String> {
    let block_bytes = if format == ImgPixelFormat::Dxt1 {
        8usize
    } else {
        16usize
    };
    let blocks_x = width.div_ceil(4);
    let blocks_y = height.div_ceil(4);
    let need = blocks_x
        .checked_mul(blocks_y)
        .and_then(|n| n.checked_mul(block_bytes))
        .ok_or_else(|| "DXT 纹理块数量溢出".to_owned())?;
    if payload.len() < need {
        return Err(format!("DXT 纹理数据不足 ({} < {need})", payload.len()));
    }
    let mut out = vec![0u8; width * height * 4];
    let mut block_rgba = [[0u8; 4]; 16];
    for by in 0..blocks_y {
        for bx in 0..blocks_x {
            let off = (by * blocks_x + bx) * block_bytes;
            let blk = &payload[off..off + block_bytes];
            match format {
                ImgPixelFormat::Dxt1 => decode_bc1_block(blk, &mut block_rgba),
                ImgPixelFormat::Dxt3 => decode_bc2_block(blk, &mut block_rgba),
                ImgPixelFormat::Dxt5 => decode_bc3_block(blk, &mut block_rgba),
                _ => unreachable!(),
            }
            for py in 0..4 {
                let y = by * 4 + py;
                if y >= height {
                    continue;
                }
                for px in 0..4 {
                    let x = bx * 4 + px;
                    if x >= width {
                        continue;
                    }
                    let di = (y * width + x) * 4;
                    out[di..di + 4].copy_from_slice(&block_rgba[py * 4 + px]);
                }
            }
        }
    }
    Ok(out)
}

fn decode_palette8(src: &[u8], width: usize, height: usize, palette: &[[u8; 4]]) -> Vec<u8> {
    let count = width * height;
    let mut out = vec![0u8; count * 4];
    for (i, &byte) in src.iter().take(count).enumerate() {
        if let Some(&c) = palette.get(byte as usize) {
            let di = i * 4;
            out[di..di + 4].copy_from_slice(&c);
        }
    }
    out
}

fn decode_alpha8(src: &[u8], width: usize, height: usize) -> Vec<u8> {
    let count = width * height;
    let mut out = vec![0u8; count * 4];
    for (i, &alpha) in src.iter().take(count).enumerate() {
        let di = i * 4;
        out[di..di + 4].copy_from_slice(&[255, 255, 255, alpha]);
    }
    out
}

#[inline]
const fn scale5(v: u16) -> u8 {
    ((v as u32 * 255) / 31) as u8
}

#[inline]
fn read_i32(buf: &[u8], off: usize) -> i32 {
    i32::from_le_bytes(buf[off..off + 4].try_into().unwrap())
}

#[inline]
fn read_u32(buf: &[u8], off: usize) -> u32 {
    u32::from_le_bytes(buf[off..off + 4].try_into().unwrap())
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::{Compression, write::ZlibEncoder};
    use std::io::Write;

    #[test]
    fn inflate_retains_only_pixels_but_checks_padding_limits_and_checksum() {
        let encode = |size| {
            let mut encoder = ZlibEncoder::new(Vec::new(), Compression::fast());
            encoder.write_all(&vec![42; size]).unwrap();
            encoder.finish().unwrap()
        };
        let expected = 8196;
        let cap = 2 * expected + 64;
        for n in [expected - 1, expected, expected + 1, cap, cap + 1] {
            let mut data = encode(n);
            let mut out = Vec::new();
            let result = (n <= cap).then_some(n);
            assert_eq!(inflate_capped(&data, expected, cap, Some(&mut out)), result);
            assert_eq!(inflate_capped(&data, expected, cap, None), result);
            assert_eq!(out.len(), expected);
            assert!(out[..n.min(expected)].iter().all(|&x| x == 42));
            *data.last_mut().unwrap() ^= 1;
            assert_eq!(inflate_capped(&data, expected, cap, Some(&mut out)), None);
            assert_eq!(inflate_capped(&data, expected, cap, None), None);
        }
    }

    #[test]
    fn truncated_zlib_is_not_a_valid_canvas_edge_even_with_all_pixels() {
        let mut encoder = ZlibEncoder::new(Vec::new(), Compression::fast());
        encoder.write_all(&[1, 2, 3, 255]).unwrap();
        let stream = encoder.finish().unwrap();
        for missing in 1..=4 {
            let short = &stream[..stream.len() - missing];
            assert_eq!(inflate_capped(short, 4, 4096, None), None);
            assert_eq!(inflate_capped(short, 4, 4096, Some(&mut Vec::new())), None);
        }
    }

    #[test]
    fn packed_pixel_conversions_match_all_16_bit_values() {
        let bytes: Vec<_> = (0..=u16::MAX).flat_map(u16::to_le_bytes).collect();
        let a = decode_argb1555(&bytes, 256, 256);
        let b = decode_argb4444(&bytes, 256, 256);
        for v in 0..=u16::MAX {
            let i = usize::from(v) * 4;
            let five = |shift: u32| ((u32::from(v) >> shift & 31) * 255 / 31) as u8;
            let four = |shift: u32| ((v >> shift & 15) * 17) as u8;
            assert_eq!(
                a[i..i + 4],
                [five(10), five(5), five(0), if v >= 32768 { 255 } else { 0 }]
            );
            assert_eq!(b[i..i + 4], [four(8), four(4), four(0), four(12)]);
        }
    }

    #[test]
    fn v5_dxt_and_raw_atlas_decode_handles_bc1_bc2_bc3_and_rotation() {
        // Build a synthetic 4x4 atlas in BC1, BC2, BC3, and raw ARGB8888, plus rotated=1 subrect.
        // In BC1/BC2/BC3: c0 = 0xF800 (red), c1 = 0x001F (blue), bits = 0x0000_0001 (px0=blue, rest=red).
        let bc1_blk: [u8; 8] = [0x00, 0xF8, 0x1F, 0x00, 0x01, 0x00, 0x00, 0x00];
        let mut bc2_blk = [0xFFu8; 16];
        bc2_blk[0] = 0x8F; // px0 alpha=0xF (255), px1 alpha=0x8 (136)
        bc2_blk[8..16].copy_from_slice(&bc1_blk);
        let mut bc3_blk = [0u8; 16];
        bc3_blk[0] = 200; // a0
        bc3_blk[1] = 100; // a1
        bc3_blk[2] = 0b00_001_000; // px0 -> a0 (200), px1 -> a1 (100)
        bc3_blk[8..16].copy_from_slice(&bc1_blk);

        // 4x4 ARGB8888 (BGRA on disk) with unique pixel (ax, ay) -> R=ax*40, G=ay*50, B=10, A=255.
        let mut raw_atlas = Vec::with_capacity(4 * 4 * 4);
        for ay in 0u8..4 {
            for ax in 0u8..4 {
                raw_atlas.extend_from_slice(&[10, ay * 50, ax * 40, 255]);
            }
        }

        let make_dds = |payload: &[u8]| {
            let mut dds = vec![0u8; DDS_HEADER_SIZE];
            dds[..4].copy_from_slice(b"DDS ");
            dds.extend_from_slice(payload);
            let mut enc = ZlibEncoder::new(Vec::new(), Compression::fast());
            enc.write_all(&dds).unwrap();
            (enc.finish().unwrap(), dds.len() as u32)
        };
        let (c_bc1, u_bc1) = make_dds(&bc1_blk);
        let (c_bc2, u_bc2) = make_dds(&bc2_blk);
        let (c_bc3, u_bc3) = make_dds(&bc3_blk);
        let mut enc_raw = ZlibEncoder::new(Vec::new(), Compression::fast());
        enc_raw.write_all(&raw_atlas).unwrap();
        let c_raw = enc_raw.finish().unwrap();
        let u_raw = raw_atlas.len() as u32;

        // 5 frames: BC1 (4x4), BC2 (4x4), BC3 (4x4), Raw unrotated (3x2 at [1..4, 0..2]),
        // Raw rotated=1 (2x3 sprite stored as 3x2 in atlas at [1..4, 0..2]).
        let mut frame_table = Vec::new();
        let mut push_v5_frame =
            |w: i32, h: i32, dds_idx: i32, l: i32, t: i32, r: i32, b: i32, rot: i32| {
                for v in [
                    TYPE_ARGB8888,
                    7,
                    w,
                    h,
                    0,
                    0,
                    0,
                    w,
                    h,
                    0,
                    dds_idx,
                    l,
                    t,
                    r,
                    b,
                    rot,
                ] {
                    frame_table.extend_from_slice(&v.to_le_bytes());
                }
            };
        push_v5_frame(4, 4, 0, 0, 0, 4, 4, 0);
        push_v5_frame(4, 4, 1, 0, 0, 4, 4, 0);
        push_v5_frame(4, 4, 2, 0, 0, 4, 4, 0);
        push_v5_frame(3, 2, 3, 1, 0, 4, 2, 0);
        push_v5_frame(2, 3, 3, 1, 0, 4, 2, 1);

        let mut dds_table = Vec::new();
        for (idx, (fmt, comp_len, uncomp_len)) in [
            (TYPE_DXT1, c_bc1.len() as u32, u_bc1),
            (TYPE_DXT3, c_bc2.len() as u32, u_bc2),
            (TYPE_DXT5, c_bc3.len() as u32, u_bc3),
            (TYPE_ARGB8888, c_raw.len() as u32, u_raw),
        ]
        .into_iter()
        .enumerate()
        {
            // A permuted ID can name another atlas with the same bounds.
            let id = [2, 0, 1, 3][idx];
            for v in [1u32, fmt as u32, id, comp_len, uncomp_len, 4, 4] {
                dds_table.extend_from_slice(&v.to_le_bytes());
            }
        }

        let mut blob = Vec::new();
        blob.extend_from_slice(b"Neople Img File\0");
        blob.extend_from_slice(&(frame_table.len() as i32).to_le_bytes());
        blob.extend_from_slice(&0i32.to_le_bytes());
        blob.extend_from_slice(&5i32.to_le_bytes());
        blob.extend_from_slice(&5i32.to_le_bytes());
        blob.extend_from_slice(&4u32.to_le_bytes()); // dds_count
        blob.extend_from_slice(&0u32.to_le_bytes()); // total_size
        blob.extend_from_slice(&0u32.to_le_bytes()); // palette_count
        blob.extend_from_slice(&dds_table);
        blob.extend_from_slice(&frame_table);
        blob.extend_from_slice(&c_bc1);
        blob.extend_from_slice(&c_bc2);
        blob.extend_from_slice(&c_bc3);
        blob.extend_from_slice(&c_raw);

        let doc = ImgDocument::parse(&blob).unwrap();
        assert_eq!(doc.version, ImgVersion::V5);
        assert_eq!(doc.frame_count(), 5);

        // BC1: px0 = blue (0,0,255,255), px1 = red (255,0,0,255)
        let f0 = doc.decode_frame_tight(&blob, 0, 0).unwrap();
        assert_eq!(&f0.rgba[0..4], &[0, 0, 255, 255]);
        assert_eq!(&f0.rgba[4..8], &[255, 0, 0, 255]);

        // BC2: px0 alpha=255, px1 alpha=136
        let f1 = doc.decode_frame_tight(&blob, 1, 0).unwrap();
        assert_eq!(&f1.rgba[0..4], &[0, 0, 255, 255]);
        assert_eq!(&f1.rgba[4..8], &[255, 0, 0, 136]);

        // BC3: px0 alpha=200, px1 alpha=100
        let f2 = doc.decode_frame_tight(&blob, 2, 0).unwrap();
        assert_eq!(&f2.rgba[0..4], &[0, 0, 255, 200]);
        assert_eq!(&f2.rgba[4..8], &[255, 0, 0, 100]);

        // Raw unrotated 3x2 at [1..4, 0..2]: (dx=0,dy=0) -> atlas(1,0) -> (40, 0, 10, 255)
        let f3 = doc.decode_frame_tight(&blob, 3, 0).unwrap();
        assert_eq!((f3.width, f3.height), (3, 2));
        assert_eq!(&f3.rgba[0..4], &[40, 0, 10, 255]);

        // Raw rotated=1 2x3 from atlas [1..4, 0..2]:
        // (dx, dy) -> ax = right-1-dy = 3-dy, ay = top+dx = dx
        // (dx=0, dy=0) -> atlas(3, 0) -> (120, 0, 10, 255)
        // (dx=1, dy=2) -> atlas(1, 1) -> (40, 50, 10, 255)
        let f4 = doc.decode_frame_tight(&blob, 4, 0).unwrap();
        assert_eq!((f4.width, f4.height), (2, 3));
        assert_eq!(&f4.rgba[0..4], &[120, 0, 10, 255]);
        let idx_1_2 = (2 * 2 + 1) * 4;
        assert_eq!(&f4.rgba[idx_1_2..idx_1_2 + 4], &[40, 50, 10, 255]);
    }

    #[test]
    fn v4_comp5_is_argb1555_and_keeps_subsequent_palette8_frames_aligned() {
        // V4/V6 format invariant:
        // Frame 0: type=0x0E, comp=5 (uncompressed), 2x1 -> 4 bytes ARGB1555, NOT 2 bytes Palette8.
        // Frame 1: type=0x0E, comp=6 (zlib), 2x1 -> 2 bytes Palette8 indices [0, 1].
        let mut enc = ZlibEncoder::new(Vec::new(), Compression::fast());
        enc.write_all(&[0u8, 1u8]).unwrap();
        let f1_zlib = enc.finish().unwrap();

        let mut blob = Vec::new();
        blob.extend_from_slice(b"Neople Img File\0");
        blob.extend_from_slice(&(72i32).to_le_bytes()); // 2 * 36
        blob.extend_from_slice(&0i32.to_le_bytes());
        blob.extend_from_slice(&4i32.to_le_bytes()); // V4
        blob.extend_from_slice(&2i32.to_le_bytes()); // 2 frames
        blob.extend_from_slice(&2u32.to_le_bytes()); // palette count = 2
        blob.extend_from_slice(&[0, 0, 0, 0, 10, 200, 30, 255]); // pal[0]=transparent, pal[1]=green
        // Frame 0: 0x0E, comp=5, 2x1, size=4 (2*2*1)
        for v in [TYPE_ARGB1555, 5, 2, 1, 4, 0, 0, 2, 1] {
            blob.extend_from_slice(&v.to_le_bytes());
        }
        // Frame 1: 0x0E, comp=6, 2x1, size=f1_zlib.len()
        for v in [TYPE_ARGB1555, 6, 2, 1, f1_zlib.len() as i32, 0, 0, 2, 1] {
            blob.extend_from_slice(&v.to_le_bytes());
        }
        // Frame 0 pixels: ARGB1555 transparent (0x0000) + opaque red (0xFC00)
        blob.extend_from_slice(&0x0000u16.to_le_bytes());
        blob.extend_from_slice(&0xFC00u16.to_le_bytes());
        // Frame 1 pixels: zlib Palette8 [0, 1]
        blob.extend_from_slice(&f1_zlib);

        let doc = ImgDocument::parse(&blob).unwrap();
        assert_eq!(doc.frames[0].format, ImgPixelFormat::Argb1555);
        assert_eq!(doc.frames[1].format, ImgPixelFormat::Palette8);

        let f0 = doc.decode_frame_tight(&blob, 0, 0).unwrap();
        assert_eq!(&f0.rgba[0..4], &[0, 0, 0, 0]);
        assert_eq!(&f0.rgba[4..8], &[255, 0, 0, 255]);

        let f1 = doc.decode_frame_tight(&blob, 1, 0).unwrap();
        assert_eq!(&f1.rgba[0..4], &[0, 0, 0, 0]);
        assert_eq!(&f1.rgba[4..8], &[10, 200, 30, 255]);
    }

    #[test]
    fn v4_empty_palette_decodes_0e_as_argb1555_and_handles_dummy_mask_stub() {
        let mut enc = ZlibEncoder::new(Vec::new(), Compression::fast());
        enc.write_all(&0x801Fu16.to_le_bytes()).unwrap(); // opaque blue ARGB1555
        let f0_zlib = enc.finish().unwrap();

        let mut blob = Vec::new();
        blob.extend_from_slice(b"Neople Img File\0");
        blob.extend_from_slice(&(180i32).to_le_bytes());
        blob.extend_from_slice(&0i32.to_le_bytes());
        blob.extend_from_slice(&4i32.to_le_bytes());
        blob.extend_from_slice(&5i32.to_le_bytes());
        blob.extend_from_slice(&0u32.to_le_bytes()); // empty palette!
        for v in [TYPE_ARGB1555, 6, 1, 1, f0_zlib.len() as i32, 0, 0, 1, 1] {
            blob.extend_from_slice(&v.to_le_bytes());
        }
        for v in [TYPE_ARGB1555, 6, 1, 1, 4, 0, 0, 1, 1] {
            blob.extend_from_slice(&v.to_le_bytes());
        }
        for v in [TYPE_ARGB1555, 6, 1, 1, 4, 0, 0, 1, 1] {
            blob.extend_from_slice(&v.to_le_bytes());
        }
        for v in [TYPE_ARGB1555, 6, 1, 1, 4, 8, 0, 8, 8] {
            blob.extend_from_slice(&v.to_le_bytes());
        }
        for v in [TYPE_ARGB1555, 6, 1, 1, 4, 7, 0, 8, 8] {
            blob.extend_from_slice(&v.to_le_bytes());
        }
        blob.extend_from_slice(&f0_zlib);
        blob.extend_from_slice(&[0x78, 0x9C, 0x63, 0x60]); // Neople 1x1 truncated dummy mask stub
        blob.extend_from_slice(&[0, 0, 0, 0]); // Neople 1x1 zeroed dummy frame stub
        blob.extend_from_slice(&[0xde, 0xad, 0xbe, 0xef]); // Off-canvas dummy frame
        blob.extend_from_slice(&[0xde, 0xad, 0xbe, 0xef]); // In-bounds corruption

        let doc = ImgDocument::parse(&blob).unwrap();
        assert_eq!(doc.frames[0].format, ImgPixelFormat::Argb1555);
        let f0 = doc.decode_frame_tight(&blob, 0, 0).unwrap();
        assert_eq!(&f0.rgba, &[0, 0, 255, 255]);

        // Dummy 1x1 stubs decode to transparent in viewer, while `valid_payload` stays strict.
        assert!(!doc.frames[1].valid_payload(&blob));
        assert!(!doc.frames[2].valid_payload(&blob));
        assert_eq!(
            &doc.decode_frame_tight(&blob, 1, 0).unwrap().rgba,
            &[0, 0, 0, 0]
        );
        assert_eq!(
            &doc.decode_frame_tight(&blob, 2, 0).unwrap().rgba,
            &[0, 0, 0, 0]
        );
        assert_eq!(
            &doc.decode_frame_tight(&blob, 3, 0).unwrap().rgba,
            &[0, 0, 0, 0]
        );
        assert!(!doc.frames[3].valid_payload(&blob));
        assert!(doc.decode_frame_tight(&blob, 4, 0).is_err());

        let mut v2_blob = blob.clone();
        v2_blob[24..28].copy_from_slice(&2i32.to_le_bytes());
        v2_blob.drain(32..36);
        let v2_doc = ImgDocument::parse(&v2_blob).unwrap();
        assert!(v2_doc.decode_frame_tight(&v2_blob, 3, 0).is_err());

        // The same placeholder also occurs with a nonempty indexed palette.
        blob[32..36].copy_from_slice(&1u32.to_le_bytes());
        blob.splice(36..36, [255; 4]);
        let doc = ImgDocument::parse(&blob).unwrap();
        assert_eq!(doc.frames[3].format, ImgPixelFormat::Palette8);
        assert_eq!(
            &doc.decode_frame_tight(&blob, 3, 0).unwrap().rgba,
            &[0, 0, 0, 0]
        );
        assert!(doc.decode_frame_tight(&blob, 4, 0).is_err());
    }

    #[test]
    fn zero_frame_img_parses_cleanly() {
        for (sig, ver) in [
            (b"Neople Image File\0".as_slice(), 1i32),
            (b"Neople Img File\0".as_slice(), 2),
        ] {
            let mut blob = vec![0u8; 32];
            blob[..sig.len()].copy_from_slice(sig);
            blob[24..28].copy_from_slice(&ver.to_le_bytes());
            blob[28..32].copy_from_slice(&0i32.to_le_bytes());
            let doc = ImgDocument::parse(&blob).unwrap();
            assert_eq!(doc.frame_count(), 0);
        }
    }

    #[test]
    fn v7_lut_multi_palette_and_uncompressed_dds_atlas_decode() {
        // V7 with flag_380=1, 2x2 ARGB1555 LUT (2 palettes of 2 colors each),
        // 1 uncompressed Palette8 atlas (comp_size=0, uncomp_size=4, 2x2) + 1 standalone DXT1 frame.
        let lut_pixels: [u16; 4] = [
            0x0000, 0xFC00, // palette 0: transparent, opaque red
            0x0000, 0x801F, // palette 1: transparent, opaque blue
        ];
        let mut lut_bytes = Vec::new();
        for p in lut_pixels {
            lut_bytes.extend_from_slice(&p.to_le_bytes());
        }
        let atlas_bytes: [u8; 4] = [0, 1, 1, 0];
        let bc1_blk: [u8; 8] = [0x00, 0xF8, 0x1F, 0x00, 0x01, 0x00, 0x00, 0x00];
        let mut enc_dxt = ZlibEncoder::new(Vec::new(), Compression::fast());
        enc_dxt.write_all(&bc1_blk).unwrap();
        let dxt_zlib = enc_dxt.finish().unwrap();

        let mut frame_table = Vec::new();
        // Frame 0: V7 atlas slice (comp=7) into uncompressed atlas 0
        for v in [TYPE_PALETTE8, 7, 2, 2, 0, 0, 0, 2, 2, 0, 0, 0, 0, 2, 2, 0] {
            frame_table.extend_from_slice(&v.to_le_bytes());
        }
        // Frame 1: standalone zlib DXT1 frame (comp=6)
        for v in [TYPE_DXT1, 6, 4, 4, dxt_zlib.len() as i32, 0, 0, 4, 4] {
            frame_table.extend_from_slice(&v.to_le_bytes());
        }

        let mut blob = Vec::new();
        blob.extend_from_slice(b"Neople Img File\0");
        blob.extend_from_slice(&(frame_table.len() as i32).to_le_bytes());
        blob.extend_from_slice(&0i32.to_le_bytes());
        blob.extend_from_slice(&7i32.to_le_bytes()); // V7
        blob.extend_from_slice(&2i32.to_le_bytes()); // 2 frames
        blob.extend_from_slice(&1u32.to_le_bytes()); // dds_count = 1
        blob.extend_from_slice(&0u32.to_le_bytes()); // total_size
        blob.extend_from_slice(&1u32.to_le_bytes()); // flag_380 = 1 (has LUT)
        blob.extend_from_slice(&(lut_bytes.len() as u32).to_le_bytes());
        blob.extend_from_slice(&2u32.to_le_bytes()); // lut_width = 2
        blob.extend_from_slice(&2u32.to_le_bytes()); // lut_height = 2
        blob.extend_from_slice(&lut_bytes);
        // DDS record 0: comp_size=0 (uncompressed!), uncomp_size=4, fmt=0x17 (Palette8), 2x2
        for v in [1u32, TYPE_PALETTE8 as u32, 0, 0, 4, 2, 2] {
            blob.extend_from_slice(&v.to_le_bytes());
        }
        blob.extend_from_slice(&frame_table);
        blob.extend_from_slice(&atlas_bytes);
        blob.extend_from_slice(&dxt_zlib);

        let doc = ImgDocument::parse(&blob).unwrap();
        assert_eq!(doc.version, ImgVersion::V7);
        assert_eq!(doc.palettes.len(), 2);

        let p0 = doc.decode_frame_tight(&blob, 0, 0).unwrap();
        assert_eq!(&p0.rgba[0..4], &[0, 0, 0, 0]);
        assert_eq!(&p0.rgba[4..8], &[255, 0, 0, 255]);

        let p1 = doc.decode_frame_tight(&blob, 0, 1).unwrap();
        assert_eq!(&p1.rgba[4..8], &[0, 0, 255, 255]);

        let dxt = doc.decode_frame_tight(&blob, 1, 0).unwrap();
        assert_eq!(&dxt.rgba[0..4], &[0, 0, 255, 255]);
        assert_eq!(&dxt.rgba[4..8], &[255, 0, 0, 255]);
    }

    #[test]
    fn v1_compact_20_byte_header_and_comp8_raw_palette_decode() {
        // V1 compact 20-byte header: [type=0x10, comp=1, w=1, h=1, size=4] + BGRA
        let mut v1 = Vec::new();
        v1.extend_from_slice(b"Neople Image File\0\0\0\0\0\0\0");
        v1.extend_from_slice(&1i32.to_le_bytes());
        v1.extend_from_slice(&1i32.to_le_bytes());
        for v in [TYPE_ARGB8888, 1, 1, 1, 4] {
            v1.extend_from_slice(&v.to_le_bytes());
        }
        v1.extend_from_slice(&[10, 20, 30, 255]);
        let doc_v1 = ImgDocument::parse(&v1).unwrap();
        let f_v1 = doc_v1.decode_frame_tight(&v1, 0, 0).unwrap();
        assert_eq!(&f_v1.rgba, &[30, 20, 10, 255]);

        // V4 comp=8: uncompressed 8-bit Palette8
        let mut v4 = Vec::new();
        v4.extend_from_slice(b"Neople Img File\0");
        v4.extend_from_slice(&36i32.to_le_bytes());
        v4.extend_from_slice(&0i32.to_le_bytes());
        v4.extend_from_slice(&4i32.to_le_bytes());
        v4.extend_from_slice(&1i32.to_le_bytes());
        v4.extend_from_slice(&2u32.to_le_bytes());
        v4.extend_from_slice(&[0, 0, 0, 0, 77, 88, 99, 255]);
        for v in [TYPE_ARGB1555, 8, 2, 1, 2, 0, 0, 2, 1] {
            v4.extend_from_slice(&v.to_le_bytes());
        }
        v4.extend_from_slice(&[0, 1]);
        let doc_v4 = ImgDocument::parse(&v4).unwrap();
        let f_v4 = doc_v4.decode_frame_tight(&v4, 0, 0).unwrap();
        assert_eq!(&f_v4.rgba[0..4], &[0, 0, 0, 0]);
        assert_eq!(&f_v4.rgba[4..8], &[77, 88, 99, 255]);
    }

    #[test]
    fn v1_compact_20_header_followed_by_16x16_frame_disambiguates_cleanly() {
        // Frame 0: compact 20-byte V1 header (comp=1, 1x1 ARGB8888, 4 bytes)
        // Frame 1: 36-byte V1 header with width=16 (0x10 == TYPE_ARGB8888) and comp=5
        let mut v1 = Vec::new();
        v1.extend_from_slice(b"Neople Image File\0\0\0\0\0\0\0");
        v1.extend_from_slice(&1i32.to_le_bytes());
        v1.extend_from_slice(&2i32.to_le_bytes());
        for v in [TYPE_ARGB8888, 1, 1, 1, 4] {
            v1.extend_from_slice(&v.to_le_bytes());
        }
        v1.extend_from_slice(&[1, 2, 3, 255]);
        for v in [TYPE_ARGB8888, 5, 16, 1, 64, 0, 0, 16, 1] {
            v1.extend_from_slice(&v.to_le_bytes());
        }
        v1.extend(std::iter::repeat_n([4, 5, 6, 255], 16).flatten());

        let doc = ImgDocument::parse(&v1).unwrap();
        assert_eq!(doc.frame_count(), 2);
        let f0 = doc.decode_frame_tight(&v1, 0, 0).unwrap();
        let f1 = doc.decode_frame_tight(&v1, 1, 0).unwrap();
        assert_eq!(&f0.rgba, &[3, 2, 1, 255]);
        assert_eq!((f1.width, f1.height), (16, 1));
        assert_eq!(&f1.rgba[..4], &[6, 5, 4, 255]);
    }

    #[test]
    fn standalone_dds_wrapped_argb8888_and_truncated_dds_and_compressed_v7_lut_and_v1_28b_final() {
        // 1. Standalone zlib-compressed DDS-wrapped Argb8888 (1x1) decodes BGRA->RGBA
        let mut dds_ok = vec![0u8; DDS_HEADER_SIZE];
        dds_ok[0..4].copy_from_slice(b"DDS ");
        dds_ok.extend_from_slice(&[10, 20, 30, 255]); // BGRA
        let mut enc = ZlibEncoder::new(Vec::new(), Compression::fast());
        enc.write_all(&dds_ok).unwrap();
        let comp_ok = enc.finish().unwrap();

        let mut dds_trunc = vec![0u8; DDS_HEADER_SIZE];
        dds_trunc[0..4].copy_from_slice(b"DDS ");
        dds_trunc.extend_from_slice(&[10, 20]); // truncated: only 2 bytes instead of 4
        let mut enc2 = ZlibEncoder::new(Vec::new(), Compression::fast());
        enc2.write_all(&dds_trunc).unwrap();
        let comp_trunc = enc2.finish().unwrap();

        let mut v2 = Vec::new();
        v2.extend_from_slice(b"Neople Img File\0");
        v2.extend_from_slice(&(72i32).to_le_bytes()); // 2 * 36
        v2.extend_from_slice(&0i32.to_le_bytes());
        v2.extend_from_slice(&2i32.to_le_bytes());
        v2.extend_from_slice(&2i32.to_le_bytes());
        for v in [TYPE_ARGB8888, 6, 1, 1, comp_ok.len() as i32, 0, 0, 1, 1] {
            v2.extend_from_slice(&v.to_le_bytes());
        }
        for v in [TYPE_ARGB8888, 6, 1, 1, comp_trunc.len() as i32, 0, 0, 1, 1] {
            v2.extend_from_slice(&v.to_le_bytes());
        }
        v2.extend_from_slice(&comp_ok);
        v2.extend_from_slice(&comp_trunc);

        let doc = ImgDocument::parse(&v2).unwrap();
        assert!(doc.frames[0].valid_payload(&v2));
        let f0 = doc.decode_frame_tight(&v2, 0, 0).unwrap();
        assert_eq!(&f0.rgba, &[30, 20, 10, 255]);
        assert!(!doc.frames[1].valid_payload(&v2));
        assert!(doc.decode_frame_tight(&v2, 1, 0).is_err());

        // 2. Zlib-compressed V7 LUT palette (2x1 ARGB1555: transparent black + opaque white)
        let lut_raw: [u8; 4] = [0x00, 0x00, 0xFF, 0xFF];
        let mut lut_enc = ZlibEncoder::new(Vec::new(), Compression::fast());
        lut_enc.write_all(&lut_raw).unwrap();
        let lut_zlib = lut_enc.finish().unwrap();
        let pals = parse_v7_lut_palettes(&lut_zlib, 2, 1).unwrap();
        assert_eq!(pals.len(), 1);
        assert_eq!(pals[0][0], [0, 0, 0, 0]);
        assert_eq!(pals[0][1], [255, 255, 255, 255]);

        // 3. 40jp-style V1 final comp==1 frame with 28-byte header preserves key_x/key_y
        let mut v1_28 = Vec::new();
        v1_28.extend_from_slice(b"Neople Image File\0\0\0\0\0\0\0");
        v1_28.extend_from_slice(&1i32.to_le_bytes());
        v1_28.extend_from_slice(&1i32.to_le_bytes());
        for v in [TYPE_ARGB8888, 1, 1, 1, 4, 12, 34] {
            v1_28.extend_from_slice(&v.to_le_bytes());
        }
        v1_28.extend_from_slice(&[7, 8, 9, 255]);
        let doc_28 = ImgDocument::parse(&v1_28).unwrap();
        assert_eq!(doc_28.frames[0].key_x, 12);
        assert_eq!(doc_28.frames[0].key_y, 34);
        assert_eq!(
            &doc_28.decode_frame_tight(&v1_28, 0, 0).unwrap().rgba,
            &[9, 8, 7, 255]
        );
    }
}

// SPDX-License-Identifier: GPL-3.0-only
//! 2D RGBA surface compositing, nearest-neighbor scaling, checkerboard preview,
//! and minimal pure-Rust 8-bit RGBA PNG encoding.

use std::io::Write;

use flate2::Compression;
use flate2::write::ZlibEncoder;

const PNG_SIG: &[u8; 8] = b"\x89PNG\r\n\x1a\n";

/// Immutable borrowed 8-bit RGBA pixel surface (`width * height * 4` bytes).
#[derive(Clone, Copy, Debug)]
pub struct RgbaSurface<'a> {
    pub rgba: &'a [u8],
    pub width: usize,
    pub height: usize,
}

/// Mutable borrowed 8-bit RGBA pixel surface (`width * height * 4` bytes).
pub struct RgbaSurfaceMut<'a> {
    pub rgba: &'a mut [u8],
    pub width: usize,
    pub height: usize,
}

/// Porter-Duff source-over RGBA blit onto a destination surface.
pub fn blit_rgba(dest: &mut RgbaSurfaceMut<'_>, src: RgbaSurface<'_>, offset: (i32, i32)) {
    blit_rgba_tinted(dest, src, offset, [255; 4]);
}

/// Porter-Duff source-over RGBA blit with multiplicative RGBA tint (for `.ani` `[RGBA]`).
pub fn blit_rgba_tinted(
    dest: &mut RgbaSurfaceMut<'_>,
    src: RgbaSurface<'_>,
    offset: (i32, i32),
    tint: [u8; 4],
) {
    blit::<false>(dest, src, offset, tint);
}

/// Single sprite on a newly zeroed canvas. Source-over then reduces to a
/// straight copy, except that invisible source RGB must stay zero.
pub(super) fn blit_rgba_on_clear(
    dest: &mut RgbaSurfaceMut<'_>,
    src: RgbaSurface<'_>,
    offset: (i32, i32),
    tint: [u8; 4],
) {
    blit::<true>(dest, src, offset, tint);
}

fn blit<const CLEAR: bool>(
    dest: &mut RgbaSurfaceMut<'_>,
    src: RgbaSurface<'_>,
    offset: (i32, i32),
    tint: [u8; 4],
) {
    let src_x = offset.0.min(0).unsigned_abs() as usize;
    let src_y = offset.1.min(0).unsigned_abs() as usize;
    let dst_x = offset.0.max(0) as usize;
    let dst_y = offset.1.max(0) as usize;
    let cols = src
        .width
        .saturating_sub(src_x)
        .min(dest.width.saturating_sub(dst_x));
    let rows = src
        .height
        .saturating_sub(src_y)
        .min(dest.height.saturating_sub(dst_y));
    if cols == 0 || rows == 0 {
        return;
    }
    let tinted = tint != [255, 255, 255, 255];
    for row in 0..rows {
        let src_start = ((src_y + row) * src.width + src_x) * 4;
        let dst_start = ((dst_y + row) * dest.width + dst_x) * 4;
        if CLEAR && !tinted {
            let source = &src.rgba[src_start..src_start + cols * 4];
            let target = &mut dest.rgba[dst_start..dst_start + cols * 4];
            for (to, &from) in target
                .as_chunks_mut::<4>()
                .0
                .iter_mut()
                .zip(source.as_chunks::<4>().0)
            {
                *to = if from[3] == 0 { [0; 4] } else { from };
            }
            continue;
        }
        for col in 0..cols {
            let si = src_start + col * 4;
            let (sr, sg, sb, sa) = if tinted {
                (
                    (src.rgba[si] as u32 * tint[0] as u32 / 255) as u8,
                    (src.rgba[si + 1] as u32 * tint[1] as u32 / 255) as u8,
                    (src.rgba[si + 2] as u32 * tint[2] as u32 / 255) as u8,
                    (src.rgba[si + 3] as u32 * tint[3] as u32 / 255) as u8,
                )
            } else {
                (
                    src.rgba[si],
                    src.rgba[si + 1],
                    src.rgba[si + 2],
                    src.rgba[si + 3],
                )
            };
            if sa == 0 {
                continue;
            }
            let di = dst_start + col * 4;
            if CLEAR || sa == 255 {
                dest.rgba[di] = sr;
                dest.rgba[di + 1] = sg;
                dest.rgba[di + 2] = sb;
                dest.rgba[di + 3] = sa;
                continue;
            }
            let da = dest.rgba[di + 3] as u32;
            let sa_u = sa as u32;
            let inv = 255 - sa_u;
            let out_a = sa_u + (da * inv) / 255;
            if out_a == 0 {
                continue;
            }
            dest.rgba[di] =
                ((sr as u32 * sa_u + dest.rgba[di] as u32 * da * inv / 255) / out_a) as u8;
            dest.rgba[di + 1] =
                ((sg as u32 * sa_u + dest.rgba[di + 1] as u32 * da * inv / 255) / out_a) as u8;
            dest.rgba[di + 2] =
                ((sb as u32 * sa_u + dest.rgba[di + 2] as u32 * da * inv / 255) / out_a) as u8;
            dest.rgba[di + 3] = out_a as u8;
        }
    }
}

/// Crisp nearest-neighbor integer upscale for pixel art sprites/icons.
pub fn scale_nearest(width: u32, height: u32, rgba: &[u8], scale: u32) -> (u32, u32, Vec<u8>) {
    let s = scale.max(1);
    let nw = width * s;
    let nh = height * s;
    (nw, nh, resize_nearest(width, height, rgba, nw, nh))
}

pub(crate) fn resize_nearest(width: u32, height: u32, rgba: &[u8], nw: u32, nh: u32) -> Vec<u8> {
    if (width, height) == (nw, nh) {
        return rgba.to_vec();
    }
    if nw == 0 || nh == 0 {
        return Vec::new();
    }
    // X samples repeat across all rows. Compute them once and reuse entire
    // destination rows on upscales (including non-integral fit-to-view sizes).
    let columns: Vec<_> = (0..nw)
        .map(|x| (u64::from(x) * u64::from(width) / u64::from(nw)) as usize)
        .collect();
    let pixels = rgba.as_chunks::<4>().0;
    let stride = nw as usize * 4;
    let mut out = Vec::with_capacity(stride * nh as usize);
    let mut previous = None;
    for y in 0..nh {
        let sy = (u64::from(y) * u64::from(height) / u64::from(nh)) as usize;
        if previous == Some(sy) {
            out.extend_from_within(out.len() - stride..);
            continue;
        }
        previous = Some(sy);
        let start = sy * width as usize;
        let row = &pixels[start..start + width as usize];
        for &sx in &columns {
            out.extend_from_slice(&row[sx]);
        }
    }
    out
}

/// Composites an RGBA sprite over a subtle transparency checkerboard, returning opaque RGBA.
pub fn composite_checkerboard(
    width: u32,
    height: u32,
    rgba: &[u8],
    dark_mode: bool,
    cell_px: u32,
) -> Vec<u8> {
    let cell = cell_px.max(2);
    let (c0, c1): ([u8; 3], [u8; 3]) = if dark_mode {
        ([40, 44, 52], [52, 57, 68])
    } else {
        ([236, 238, 242], [220, 224, 230])
    };
    let mut out = vec![255u8; (width as usize) * (height as usize) * 4];
    for y in 0..height {
        let cy = (y / cell) & 1;
        for x in 0..width {
            let bg = if ((x / cell) & 1) == cy { c0 } else { c1 };
            let i = ((y as usize) * (width as usize) + (x as usize)) * 4;
            let a = rgba[i + 3] as u32;
            let inv = 255 - a;
            out[i] = ((rgba[i] as u32 * a + bg[0] as u32 * inv) / 255) as u8;
            out[i + 1] = ((rgba[i + 1] as u32 * a + bg[1] as u32 * inv) / 255) as u8;
            out[i + 2] = ((rgba[i + 2] as u32 * a + bg[2] as u32 * inv) / 255) as u8;
            out[i + 3] = 255;
        }
    }
    out
}

/// Encodes non-premultiplied 8-bit RGBA pixels (`width * height * 4` bytes) into a valid PNG.
pub fn encode_rgba_png(width: u32, height: u32, rgba: &[u8]) -> Result<Vec<u8>, String> {
    let expected = (width as usize)
        .checked_mul(height as usize)
        .and_then(|n| n.checked_mul(4))
        .ok_or_else(|| "图像尺寸溢出".to_owned())?;
    if width == 0 || height == 0 || rgba.len() != expected {
        return Err("RGBA 像素缓冲区与尺寸不匹配".into());
    }

    let stride = (width as usize) * 4;
    let mut raw = Vec::with_capacity((stride + 1) * (height as usize));
    for row in 0..height as usize {
        raw.push(0);
        raw.extend_from_slice(&rgba[row * stride..(row + 1) * stride]);
    }

    let mut enc = ZlibEncoder::new(Vec::new(), Compression::fast());
    enc.write_all(&raw)
        .map_err(|e| format!("PNG zlib 压缩失败: {e}"))?;
    let idat = enc
        .finish()
        .map_err(|e| format!("PNG zlib 结束失败: {e}"))?;

    let mut out = Vec::with_capacity(64 + idat.len());
    out.extend_from_slice(PNG_SIG);

    let mut ihdr = [0u8; 13];
    ihdr[0..4].copy_from_slice(&width.to_be_bytes());
    ihdr[4..8].copy_from_slice(&height.to_be_bytes());
    ihdr[8] = 8; // bit depth
    ihdr[9] = 6; // color type: RGBA
    ihdr[10] = 0; // compression
    ihdr[11] = 0; // filter
    ihdr[12] = 0; // interlace
    write_chunk(&mut out, b"IHDR", &ihdr);
    write_chunk(&mut out, b"IDAT", &idat);
    write_chunk(&mut out, b"IEND", &[]);
    Ok(out)
}

fn write_chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    let crc_start = out.len();
    out.extend_from_slice(kind);
    out.extend_from_slice(data);
    let crc = crc32fast::hash(&out[crc_start..]);
    out.extend_from_slice(&crc.to_be_bytes());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nearest_reuses_rows_without_rounding_or_changing_hidden_rgb() {
        let (w, h) = (7u32, 5u32);
        let rgba: Vec<_> = (0..w * h).flat_map(u32::to_le_bytes).collect();
        for (nw, nh) in [(1, 1), (3, 4), (7, 5), (11, 8), (21, 15), (2, 12), (9, 1)] {
            let scaled = resize_nearest(w, h, &rgba, nw, nh);
            assert_eq!(scaled.len(), (nw * nh * 4) as usize);
            for (i, px) in scaled.as_chunks::<4>().0.iter().enumerate() {
                let (x, y) = (i as u32 % nw, i as u32 / nw);
                assert_eq!(u32::from_le_bytes(*px), (y * h / nh) * w + x * w / nw);
            }
        }
    }

    #[test]
    fn clear_canvas_matches_source_over_for_clipping_tint_and_hidden_rgb() {
        let pixels: Vec<_> = (0..=255).flat_map(|a| [255 - a, 201, 45, a]).collect();
        let src = RgbaSurface {
            rgba: &pixels,
            width: 16,
            height: 16,
        };
        for offset in [(0, 0), (-4, 2), (4, -3), (15, 15), (i32::MIN, i32::MAX)] {
            for tint in [[255; 4], [51, 255, 128, 135], [0; 4]] {
                let render = |clear: bool| {
                    let mut rgba = vec![0; 16 * 16 * 4];
                    let mut dest = RgbaSurfaceMut {
                        rgba: &mut rgba,
                        width: 16,
                        height: 16,
                    };
                    if clear {
                        blit_rgba_on_clear(&mut dest, src, offset, tint);
                    } else {
                        blit_rgba_tinted(&mut dest, src, offset, tint);
                    }
                    rgba
                };
                assert_eq!(render(true), render(false));
            }
        }
    }
}

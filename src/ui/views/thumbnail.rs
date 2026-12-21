// SPDX-License-Identifier: GPL-3.0-only
use std::ops::Range;

use cpui::Bitmap;

use crate::core::media::DecodedImage;

// Ordinary icons can use CPUI directly. Large sprites need a scan with
// scratch space proportional to the thumbnail's width, even for very wide images.
const NATIVE_SCALE_PIXELS: u64 = 512 * 512;
// Limit work between cancellation checks. A chunk of 65,536 pixels also
// keeps each unweighted sum of byte-channel × alpha within u32.
const SCAN_PIXELS: usize = 65_536;

pub(super) fn scaled_thumbnail(
    image: DecodedImage,
    max_edge: u32,
    active: impl Fn() -> bool,
) -> Option<Bitmap> {
    let DecodedImage {
        width,
        height,
        rgba,
        ..
    } = image;
    if max_edge == 0 || width == 0 || height == 0 || !active() {
        return None;
    }
    let edge = width.max(height);
    if edge <= max_edge {
        return Bitmap::from_rgba(width, height, rgba);
    }
    let area = u64::from(width) * u64::from(height);
    let expected = usize::try_from(area).ok()?.checked_mul(4)?;
    if rgba.len() != expected {
        return None;
    }
    let fit = |side| (u64::from(side) * u64::from(max_edge) / u64::from(edge)).max(1) as u32;
    let target = (fit(width), fit(height));
    let pixels = if area <= NATIVE_SCALE_PIXELS {
        cpui_render::scale_rgba(&rgba, width, (0, 0, width, height), target)
    } else {
        reduce_area(rgba.as_chunks::<4>().0, (width, height), target, &active)?
    };
    Bitmap::from_rgba(target.0, target.1, pixels)
}

struct Span {
    full: Range<usize>,
    leading: u64,
    trailing: u64,
}

impl Span {
    // Coordinates are in units of 1 / target source pixels. A full source
    // pixel has weight target, and each destination span has total weight source.
    fn new(index: u64, source: u64, target: u64) -> Self {
        let start = index * source;
        let stop = start + source;
        let first = start.div_ceil(target);
        Self {
            full: first as usize..(stop / target) as usize,
            leading: first * target - start,
            trailing: stop % target,
        }
    }
}

fn premultiply([r, g, b, a]: [u8; 4]) -> [u32; 4] {
    let a = u32::from(a);
    [u32::from(r) * a, u32::from(g) * a, u32::from(b) * a, a]
}

fn reduce_area(
    source: &[[u8; 4]],
    (width, height): (u32, u32),
    (w, h): (u32, u32),
    active: impl Fn() -> bool,
) -> Option<Vec<u8>> {
    let (width, height) = (u64::from(width), u64::from(height));
    let (w, h) = (u64::from(w), u64::from(h));
    let area = width * height;
    // Bound the weighted sums and the additions used for rounding them.
    area.checked_mul(255 * 256)?;
    let columns: Vec<_> = (0..w).map(|x| Span::new(x, width, w)).collect();
    let mut sums = vec![[0; 4]; columns.len()];
    let mut output = Vec::with_capacity((w * h * 4) as usize);
    let stride = width as usize;
    let strip_size = stride * (SCAN_PIXELS / stride).max(1);
    for y in 0..h {
        sums.fill([0; 4]);
        let rows = Span::new(y, height, h);
        let start = rows.full.start - usize::from(rows.leading != 0);
        let end = rows.full.end + usize::from(rows.trailing != 0);
        let mut sy = start;
        for strip in source[start * stride..end * stride].chunks(strip_size) {
            active().then_some(())?;
            for row in strip.chunks_exact(stride) {
                let weight = if sy < rows.full.start {
                    rows.leading
                } else if sy == rows.full.end {
                    rows.trailing
                } else {
                    h
                };
                sy += 1;
                for (span, sum) in columns.iter().zip(&mut sums) {
                    let mut full = [0; 4];
                    for chunk in row[span.full.clone()].chunks(SCAN_PIXELS) {
                        if stride > SCAN_PIXELS {
                            active().then_some(())?;
                        }
                        let mut partial = [0; 4];
                        for &pixel in chunk {
                            let [r, g, b, a] = premultiply(pixel);
                            partial[0] += r;
                            partial[1] += g;
                            partial[2] += b;
                            partial[3] += a;
                        }
                        for c in 0..4 {
                            full[c] += u64::from(partial[c]);
                        }
                    }
                    let leading = if span.leading == 0 {
                        [0; 4]
                    } else {
                        premultiply(row[span.full.start - 1])
                    };
                    let trailing = if span.trailing == 0 {
                        [0; 4]
                    } else {
                        premultiply(row[span.full.end])
                    };
                    for c in 0..4 {
                        sum[c] += (full[c] * w
                            + u64::from(leading[c]) * span.leading
                            + u64::from(trailing[c]) * span.trailing)
                            * weight;
                    }
                }
            }
        }
        for &[r, g, b, a] in &sums {
            let alpha = ((a + area / 2) / area) as u8;
            if alpha == 0 {
                output.extend([0; 4]);
            } else {
                let color = |c| ((c + a / 2) / a) as u8;
                output.extend([color(r), color(g), color(b), alpha]);
            }
        }
    }
    Some(output)
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::*;
    use crate::core::media::ImgPixelFormat;

    fn image(width: u32, height: u32, rgba: Vec<u8>) -> DecodedImage {
        DecodedImage {
            width,
            height,
            rgba,
            raw_width: width,
            raw_height: height,
            key_x: 0,
            key_y: 0,
            max_width: width,
            max_height: height,
            format: ImgPixelFormat::Argb8888,
            resolved_frame: 0,
        }
    }

    #[test]
    fn ordinary_thumbnail_preserves_unscaled_pixels_and_ignores_hidden_color_on_resize() {
        let source = image(
            4,
            1,
            [255, 0, 0, 255, 0, 0, 255, 0, 0, 255, 0, 255, 0, 255, 0, 255].to_vec(),
        );
        let full = scaled_thumbnail(source.clone(), 4, || true).unwrap();
        assert_eq!(full.rgba(), source.rgba);

        let thumbnail = scaled_thumbnail(source, 2, || true).unwrap();
        assert_eq!(thumbnail.size(), (2, 1));
        assert_eq!(thumbnail.rgba(), &[255, 0, 0, 128, 0, 255, 0, 255]);
    }

    #[test]
    fn large_thumbnail_keeps_a_one_pixel_line_on_transparent_background() {
        // Column 1 fell between the previous point samples on this frame.
        let (width, height) = (1024, 513);
        let mut rgba = [0, 0, 255, 0].repeat(width * height);
        for row in rgba.chunks_exact_mut(width * 4) {
            row[4..8].copy_from_slice(&[255, 0, 0, 255]);
        }
        let thumbnail =
            scaled_thumbnail(image(width as u32, height as u32, rgba), 54, || true).unwrap();
        assert_eq!(thumbnail.size(), (54, 27));
        for row in thumbnail.rgba().as_chunks::<{ 54 * 4 }>().0 {
            assert_eq!(&row[..4], &[255, 0, 0, 13]);
            assert!(row[4..].iter().all(|&value| value == 0));
        }
    }

    #[test]
    fn integer_box_integrator_matches_native_fractional_coverage() {
        for (width, height, w, h) in [(7, 5, 4, 3), (9, 1, 1, 1), (1, 17, 1, 6), (19, 11, 3, 2)] {
            let rgba: Vec<_> = (0..width * height * 4).map(|i| (i * 71) as u8).collect();
            let original = cpui_render::scale_rgba(&rgba, width, (0, 0, width, height), (w, h));
            let reduced =
                reduce_area(rgba.as_chunks::<4>().0, (width, height), (w, h), || true).unwrap();
            // The native filter uses f32 weights, which may round exact halves differently.
            assert_eq!(reduced.len(), original.len());
            assert!(
                reduced
                    .iter()
                    .zip(original)
                    .all(|(a, b)| a.abs_diff(b) <= 1)
            );
        }
    }

    #[test]
    fn thumbnail_rejects_invalid_input_and_stops_during_reduction_on_cancellation() {
        assert!(scaled_thumbnail(image(1024, 1, vec![0; 4]), 2, || true).is_none());
        assert!(scaled_thumbnail(image(0, 1, vec![]), 2, || true).is_none());
        assert!(scaled_thumbnail(image(1, 1, vec![0; 4]), 0, || true).is_none());

        for (w, h) in [(1024, 513), (1_000_000, 1), (1, 1_000_000)] {
            let calls = Cell::new(0);
            let source = image(w, h, vec![0; (w * h * 4) as usize]);
            // Even a one-pixel output has checkpoints within the source scan.
            let cancelled = scaled_thumbnail(source, 1, || {
                calls.set(calls.get() + 1);
                calls.get() <= 3
            });
            assert!(cancelled.is_none(), "{w}×{h}");
            assert_eq!(calls.get(), 4);
        }
    }
}

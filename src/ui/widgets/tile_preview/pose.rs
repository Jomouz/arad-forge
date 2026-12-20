// SPDX-License-Identifier: GPL-3.0-only
//! Transform a tight IMG around the ANI origin, not around its cropped center.
use super::Picture;
use crate::core::media::{AniData, AniFrame};
use cpui::Bitmap;

/// Delay-only duplicates should not consume the static preview's decode limit.
pub(super) fn candidates(ani: &AniData) -> impl Iterator<Item = &AniFrame> {
    let mut tried: Vec<&AniFrame> = Vec::new();
    ani.frames
        .iter()
        .filter(move |&f| {
            if f.image_path.is_empty()
                || f.rgba[3] == 0
                || tried.iter().any(|prev| {
                    prev.image_path == f.image_path
                        && prev.frame_index == f.frame_index
                        && prev.rgba == f.rgba
                        && prev.additive == f.additive
                        && prev.pos_x == f.pos_x
                        && prev.pos_y == f.pos_y
                        && prev.rotate == f.rotate
                        && prev.rate_x == f.rate_x
                        && prev.rate_y == f.rate_y
                })
            {
                return false;
            }
            tried.push(f);
            true
        })
        .take(8)
}

impl Picture {
    pub(super) fn visible(&self) -> bool {
        self.image
            .rgba()
            .as_chunks::<4>()
            .0
            .iter()
            .any(|p| p[3] != 0)
    }

    pub(super) fn pose(
        mut self,
        f: &AniFrame,
        budget: &mut usize,
        active: &dyn Fn() -> bool,
    ) -> Option<Self> {
        let (sx, sy) = (f.rate_x, f.rate_y);
        if ![sx, sy].iter().all(|v| (0.001..=16.).contains(&v.abs())) || !f.rotate.is_finite() {
            return None;
        }
        let x = f.pos_x.checked_add(self.x)?;
        let y = f.pos_y.checked_add(self.y)?;
        if x.unsigned_abs() > 65536 || y.unsigned_abs() > 65536 {
            return None;
        }
        let (x, y) = (x as f32, y as f32);
        let (w, h) = (self.w as f32, self.h as f32);
        // CPUI can scale the original texture without a second RGBA allocation.
        if sx > 0. && sy > 0. && f.rotate == 0. {
            self.x = (x * sx).round() as i32;
            self.y = (y * sy).round() as i32;
            self.w = (w * sx).round().max(1.) as u32;
            self.h = (h * sy).round().max(1.) as u32;
            return (self.w <= 4096 && self.h <= 4096).then_some(self);
        }
        let (sin, cos) = f.rotate.sin_cos();
        let transform = |u: f32, v: f32| (u * sx * cos - v * sy * sin, u * sx * sin + v * sy * cos);
        let (cx, cy) = transform(x + w * 0.5, y + h * 0.5);
        let dw = (w * sx * cos).abs() + (h * sy * sin).abs();
        let dh = (w * sx * sin).abs() + (h * sy * cos).abs();
        let (left, top) = ((cx - dw * 0.5).floor(), (cy - dh * 0.5).floor());
        let width = ((cx + dw * 0.5).ceil() - left) as usize;
        let height = ((cy + dh * 0.5).ceil() - top) as usize;
        if !(1..=4096).contains(&width) || !(1..=4096).contains(&height) {
            return None;
        }
        *budget = budget.checked_sub(width * height)?;
        if !active() {
            return None;
        }
        let mut pixels = vec![0; width * height * 4];
        for (i, pixel) in pixels.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            if i % 16384 == 0 && !active() {
                return None;
            }
            let u = left + (i % width) as f32 + 0.5;
            let v = top + (i / width) as f32 + 0.5;
            let px = (u * cos + v * sin) / sx - x;
            let py = (v * cos - u * sin) / sy - y;
            if (0.0..w).contains(&px) && (0.0..h).contains(&py) {
                let src = (py as usize * self.w as usize + px as usize) * 4;
                pixel.copy_from_slice(&self.image.rgba()[src..src + 4]);
            }
        }
        Some(Self {
            x: left as i32,
            y: top as i32,
            w: width as u32,
            h: height as u32,
            image: Bitmap::from_rgba(width as u32, height as u32, pixels)?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pose_preserves_origin_scale_and_mirror_and_rejects_invalid_transforms() {
        let picture = Picture {
            image: Bitmap::from_rgba(2, 1, vec![1, 2, 3, 255, 0, 0, 0, 0]).unwrap(),
            x: 2,
            y: 4,
            w: 2,
            h: 1,
        };
        let mut f = AniFrame {
            pos_x: -5,
            pos_y: -6,
            rate_x: 2.,
            ..Default::default()
        };
        let mut budget = 8;
        let scaled = picture.clone().pose(&f, &mut budget, &|| true).unwrap();
        assert_eq!((scaled.x, scaled.y, scaled.w, scaled.h), (-6, -2, 4, 1));
        assert_eq!(budget, 8);
        f.rate_x = -1.;
        let flipped = picture.clone().pose(&f, &mut budget, &|| true).unwrap();
        assert_eq!((flipped.x, flipped.y), (1, -2));
        assert_eq!(flipped.image.rgba(), &[0, 0, 0, 0, 1, 2, 3, 255]);
        assert_eq!(budget, 6);
        f.rate_x = 1.;
        f.rotate = std::f32::consts::FRAC_PI_2;
        let rotated = picture.clone().pose(&f, &mut 32, &|| true).unwrap();
        assert_eq!(
            rotated
                .image
                .rgba()
                .as_chunks::<4>()
                .0
                .iter()
                .filter(|p| p[3] > 0)
                .count(),
            1
        );
        assert!(picture.clone().pose(&f, &mut 32, &|| false).is_none());
        assert!(picture.clone().pose(&f, &mut 0, &|| true).is_none());
        f.rotate = f32::NAN;
        assert!(picture.clone().pose(&f, &mut budget, &|| true).is_none());
        f.rotate = 0.;
        f.pos_x = i32::MAX;
        assert!(picture.pose(&f, &mut budget, &|| true).is_none());
    }
}

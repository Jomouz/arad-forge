// SPDX-License-Identifier: GPL-3.0-only
//! Display-only matte and alpha inspection. Never edit the transparent source
//! shared with the PNG exporter, animation cache or other media consumers.

use cpui::{Bitmap, Color, Ui};

use crate::core::media::canvas::resize_nearest;

const GRAY: u8 = 0x76;

pub(crate) fn gray_matte() -> Color {
    Color::hex(u32::from(GRAY) * 0x010101)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct PreviewOptions {
    pub(super) gray: bool,
    pub(super) enhance: bool,
}

impl Default for PreviewOptions {
    fn default() -> Self {
        Self {
            gray: true,
            enhance: true,
        }
    }
}

impl PreviewOptions {
    pub(super) fn matte(self, fallback: Color) -> Color {
        if self.gray { gray_matte() } else { fallback }
    }

    pub(super) fn controls(&mut self, ui: &mut Ui<'_>) {
        ui.row().items_center().gap(12).children(|ui| {
            ui.checkbox(&mut self.gray, "灰色背景");
            ui.checkbox(&mut self.enhance, "增强半透明");
        });
    }

    pub(super) fn bitmap(
        self,
        source: (u32, u32),
        target: (u32, u32),
        rgba: &[u8],
    ) -> Option<Bitmap> {
        #[cfg(test)]
        super::hover_tests::BITMAP_BUILDS.set(super::hover_tests::BITMAP_BUILDS.get() + 1);
        let (w, h) = target;
        if source == target && !self.gray && !self.enhance {
            return Bitmap::from_rgba(w, h, rgba);
        }
        let mut pixels = resize_nearest(source.0, source.1, rgba, w, h);
        for pixel in pixels.as_chunks_mut::<4>().0 {
            // Opaque artwork and transparent margins need no blend math.
            match pixel[3] {
                255 => continue,
                0 => {
                    if self.gray {
                        *pixel = [GRAY, GRAY, GRAY, 255];
                    }
                    continue;
                }
                _ => {}
            }
            if self.enhance {
                // Opacity of four superimposed copies. Unlike multiplying alpha
                // and clamping, this keeps a smooth roll-off at bright edges.
                let inv = 255 - u32::from(pixel[3]);
                let twice = (inv * inv + 127) / 255;
                pixel[3] = (255 - (twice * twice + 127) / 255) as u8;
            }
            if self.gray {
                let a = u16::from(pixel[3]);
                let base = u16::from(GRAY) * (255 - a);
                for c in &mut pixel[..3] {
                    *c = ((u16::from(*c) * a + base + 127) / 255) as u8;
                }
                pixel[3] = 255;
            }
        }
        Bitmap::from_rgba(w, h, pixels)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preview_toggles_are_independent_and_do_not_modify_the_source() {
        let src = [3, 8, 2, 0, 255, 255, 255, 17, 11, 15, 22, 255];
        let original = src;
        let mut options = PreviewOptions::default();
        let render = |opts: PreviewOptions| opts.bitmap((3, 1), (3, 1), &src).unwrap();
        let enhanced = render(options);
        assert_eq!(&enhanced.rgba()[..4], &[118, 118, 118, 255]);
        assert_eq!(&enhanced.rgba()[8..], &src[8..]);
        options.enhance = false;
        let natural = render(options);
        assert_eq!(&natural.rgba()[4..8], &[127, 127, 127, 255]);
        assert!(enhanced.rgba()[4] > natural.rgba()[4] + 20);
        options.gray = false;
        assert_eq!(render(options).rgba(), original);
        options.enhance = true;
        let transparent = render(options);
        assert_eq!(&transparent.rgba()[..7], &src[..7]);
        assert!(transparent.rgba()[7] > 17);
        assert_eq!(&transparent.rgba()[8..], &src[8..]);
        assert_eq!(src, original);
    }
}

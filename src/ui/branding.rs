// SPDX-License-Identifier: GPL-3.0-only
use std::sync::OnceLock;

use cpui::Bitmap;

/// Shared application artwork, decoded once and embedded in the executable.
pub fn app_icon() -> &'static Bitmap {
    static ICON: OnceLock<Bitmap> = OnceLock::new();
    ICON.get_or_init(|| {
        Bitmap::from_png(include_bytes!("../../assets/icons/arad-forge.png"))
            .expect("embedded AradForge icon must be a valid PNG")
    })
}

/// Original artwork for surfaces large enough to show its detail.
pub(crate) fn app_artwork() -> &'static Bitmap {
    static ARTWORK: OnceLock<Bitmap> = OnceLock::new();
    ARTWORK.get_or_init(|| {
        Bitmap::from_png(include_bytes!("../../assets/icons/arad-forge-source.png"))
            .expect("embedded AradForge artwork must be a valid PNG")
    })
}

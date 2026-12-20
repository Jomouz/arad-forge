// SPDX-License-Identifier: GPL-3.0-only
//! Pure-Rust Neople media engine: `.img` (V1/V2/V4/V6), `.ani` (text + S2A5 binary),
//! `ImagePacks2` NPK library resolver, 2D RGBA surface compositing, and PNG encoder.

pub mod ani;
pub mod audio;
pub mod canvas;
pub mod img;
pub mod pack_library;

pub use ani::{
    AniData, AniFrame, FramePixels, RenderedAniFrame, RenderedAnimation, parse_ani,
    prepare_ani_frames, render_ani_frames,
};
pub use canvas::{
    RgbaSurface, RgbaSurfaceMut, blit_rgba, blit_rgba_tinted, composite_checkerboard,
    encode_rgba_png, scale_nearest,
};
pub use img::{DecodedImage, ImgDocument, ImgFrameMeta, ImgPixelFormat, ImgVersion};
pub use pack_library::{ImagePackLibrary, ImgResolveResult};

// SPDX-License-Identifier: GPL-3.0-only
//! NKPI solid container engine (S4A21 / 17.x / 18.x).

pub mod archive;
pub mod decompiler;
pub(crate) mod text_repair;
pub(crate) mod wide_pool;

pub use archive::{NkpiArchive, NkpiEntry};

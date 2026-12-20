// SPDX-License-Identifier: GPL-3.0-only
//! Single-binary integration test suite (CPUI-style aggregation for fast link times).

mod appearance;
mod archive;
mod cash_shop;
mod catalog;
mod cli;
mod deferred;
mod diagnostics;
mod fixtures;
mod game_data;
mod interfaces;
mod map;
mod mcp;
mod media;
mod media_audio;
mod real_review;
mod script;
mod service;
mod sound;
mod stream;

#[cfg(feature = "gui")]
mod editor_hover;
#[cfg(feature = "gui")]
mod ui_audio;
#[cfg(feature = "gui")]
mod ui_cash_shop;
#[cfg(feature = "gui")]
mod ui_diagnostics;
#[cfg(feature = "gui")]
mod ui_offscreen;
#[cfg(feature = "gui")]
mod ui_review;
#[cfg(feature = "gui")]
mod ui_tile;
#[cfg(feature = "gui")]
mod ui_window_interactions;
#[cfg(feature = "gui")]
mod visual_reliability;

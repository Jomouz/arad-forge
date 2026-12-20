// SPDX-License-Identifier: GPL-3.0-only
//! Headless core engine. Archive operations can use parallel iterators and background indexing.
//! - `archive`: multi-format PVF / NKPI / JP2006 / Protected / NPK containers, crypto, hashing, tree index
//! - `media`: pure-Rust Neople IMG (V1/V2/V4/V6), ANI (text & S2A5 binary), `ImagePacks2` loader, PNG export
//! - `text`: CJK encoding detection, lossless mixed-encoding engine, hex view, matcher, wrapping
//! - `script`: PVF script buffer, lexer, folding/outline structure, search, safe formatter, path resolution
//! - `catalog`: three-tier tag comment library, FileType voting, native comment collector, PraseInfo, directory dict
//! - `game_data`: typed views and indexes, with structured edits for shops, skills and drops
//! - `memory`: cross-platform process memory queries

pub mod archive;
pub mod catalog;
pub mod game_data;
pub mod media;
pub mod memory;
pub mod script;
pub mod text;

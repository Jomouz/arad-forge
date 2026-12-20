// SPDX-License-Identifier: GPL-3.0-only
//! Text & encoding engine: CJK encoding detection, lossless mixed-encoding codec,
//! Simplified-to-Traditional Chinese mapping, wildcard/regex search, JSON, hex dump, and soft wrapping.

pub mod detect;
pub mod display;
pub mod encoding;
pub(crate) mod greed;
pub mod json;
pub mod mixed;
pub mod search;
pub(crate) mod str_profile;

pub use display::{
    encode_base64, format_count, hex_line, hex_row_count, soft_wrap, truncate_chars,
};
pub use encoding::{EncodingChoice, TextEncoding, app_config_dir, to_traditional};
pub use json::{JsonValue, parse_json, to_json_compact, to_json_pretty};
pub use search::{KeywordMatcher, SearchOptions, find_all, like, replace_all};

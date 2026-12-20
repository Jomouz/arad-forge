// SPDX-License-Identifier: GPL-3.0-only
//! MCP tool responses, text limits and temporary spill files for oversized output.

use std::fs;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

use crate::core::text::json::MAX_JSON_FRAME_BYTES;
use crate::core::text::{JsonValue, to_json_compact, to_json_pretty};

use super::plan;

const MAX_TOOL_TEXT_LINES: usize = 2_000;
const MAX_TOOL_TEXT_BYTES: usize = 50 * 1024;
const SPILL_FILE_TTL_SECS: u64 = 3_600;

static SPILL_SEQ: AtomicU64 = AtomicU64::new(1);

pub(super) fn tool_ok(label: &str, payload: &JsonValue) -> JsonValue {
    let compact = to_json_compact(payload);
    if label == "pvf_export_plan" {
        // The plan is a machine-readable document: never return a truncated JSON prefix.
        if compact.len() > MAX_JSON_FRAME_BYTES {
            return tool_error(plan::TOO_LARGE);
        }
        return tool_response(compact, false);
    }
    if compact.len() > MAX_TOOL_TEXT_BYTES {
        // Don't keep two serializations alive while preparing the spill file.
        drop(compact);
        tool_text(label, to_json_pretty(payload))
    } else {
        tool_text(label, compact)
    }
}

pub(super) fn tool_text(label: &str, text: String) -> JsonValue {
    tool_response(truncate_mcp_text(label, text), false)
}

pub(super) fn tool_error(msg: &str) -> JsonValue {
    tool_response(msg.to_owned(), true)
}

fn tool_response(text: String, is_error: bool) -> JsonValue {
    JsonValue::obj(vec![
        (
            "content",
            JsonValue::Array(vec![JsonValue::obj(vec![
                ("type", JsonValue::String("text".into())),
                ("text", JsonValue::String(text)),
            ])]),
        ),
        ("isError", JsonValue::Bool(is_error)),
    ])
}

fn truncate_mcp_text(label: &str, text: String) -> String {
    let total_bytes = text.len();
    if total_bytes <= MAX_TOOL_TEXT_BYTES && text.lines().count() <= MAX_TOOL_TEXT_LINES {
        return text;
    }
    let mut kept = String::with_capacity(MAX_TOOL_TEXT_BYTES.min(total_bytes) + 160);
    for (idx, line) in text.lines().enumerate() {
        if idx >= MAX_TOOL_TEXT_LINES {
            break;
        }
        let add_len = line.len() + usize::from(idx > 0);
        if kept.len() + add_len > MAX_TOOL_TEXT_BYTES {
            if kept.is_empty() {
                let mut cut = MAX_TOOL_TEXT_BYTES.min(line.len());
                while cut > 0 && !line.is_char_boundary(cut) {
                    cut -= 1;
                }
                kept.push_str(&line[..cut]);
            }
            break;
        }
        if idx > 0 {
            kept.push('\n');
        }
        kept.push_str(line);
    }
    if let Some(full_path) = spill_full_output(label, &text) {
        kept.push_str(&format!(
            "\n\n[Output truncated to {MAX_TOOL_TEXT_LINES} lines or 50.0KB (total {total_bytes}B). Full output: {full_path}]"
        ));
    } else {
        kept.push_str(&format!(
            "\n\n[Output truncated to {MAX_TOOL_TEXT_LINES} lines or 50.0KB (total {total_bytes}B); narrow max_lines / sections / limit]"
        ));
    }
    kept
}

fn spill_full_output(label: &str, full_text: &str) -> Option<String> {
    let dir = std::env::temp_dir().join("arad-forge-mcp");
    fs::create_dir_all(&dir).ok()?;
    // Sweep stale spill files (> 1h) so temp storage never grows unbounded.
    if let Ok(entries) = fs::read_dir(&dir) {
        let now = SystemTime::now();
        for entry in entries.flatten() {
            if let Ok(meta) = entry.metadata()
                && let Ok(modified) = meta.modified()
                && now
                    .duration_since(modified)
                    .is_ok_and(|age| age > Duration::from_secs(SPILL_FILE_TTL_SECS))
            {
                let _ = fs::remove_file(entry.path());
            }
        }
    }
    let safe_label: String = label
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let seq = SPILL_SEQ.fetch_add(1, Ordering::Relaxed);
    let path = dir.join(format!("{safe_label}_{}_{seq}.txt", std::process::id()));
    fs::write(&path, full_text.as_bytes()).ok()?;
    Some(path.display().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exported_plan_stays_intact_above_the_preview_limit() {
        let payload = JsonValue::obj(vec![(
            "plan",
            JsonValue::String("x".repeat(MAX_TOOL_TEXT_BYTES)),
        )]);
        let expected = to_json_compact(&payload);
        assert!(expected.len() > MAX_TOOL_TEXT_BYTES);
        let response = tool_ok("pvf_export_plan", &payload);
        assert!(!response.get_bool("isError", true));
        let content = response.get("content").unwrap().as_array().unwrap();
        assert_eq!(content[0].get_str("text"), Some(expected.as_str()));
    }
}

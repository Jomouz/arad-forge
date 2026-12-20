// SPDX-License-Identifier: GPL-3.0-only
//! Rebuild the symbolic bookmark index, then check actual archive occurrences without writes.
use arad_forge::core::archive::{DecompileMode, Rendered, Source};
use arad_forge::core::catalog::summary::{enum_bookmark_index, section_symbol_value};
use arad_forge::core::catalog::{TagStore, clean_bookmark_summary};
use arad_forge::core::script::{structure::analyze, syntax::line_string_states};
use arad_forge::core::text::EncodingChoice;
use arad_forge::service::WorkspaceSession;
use std::collections::BTreeMap;
use std::path::Path;

fn main() -> Result<(), String> {
    let store = TagStore::from_tsv(include_str!("../assets/tag_comments.tsv"));
    println!(
        "LIBRARY\tentries={}\ttags={}",
        store.library_entry_count(),
        store.library_tag_count()
    );
    let mut indexed_rows = 0;
    let mut enum_entries = 0;
    let mut no_heading = 0;
    let mut conflicts = 0;
    let mut entries: Vec<_> = store.library_entries().iter().collect();
    entries.sort_by_key(|(tag, _)| *tag);
    for (tag, rows) in entries {
        for row in rows {
            let index = enum_bookmark_index(&row.comment);
            if index.is_empty() {
                continue;
            }
            enum_entries += 1;
            let heading = clean_bookmark_summary(&row.comment, 80);
            if heading.is_none() {
                no_heading += 1;
            }
            for (value, label) in index {
                indexed_rows += 1;
                if label.is_none() {
                    conflicts += 1;
                }
                println!(
                    "INDEX\t{tag}\t{:?}\t{value}\t{}\t{}",
                    row.file_type,
                    label.unwrap_or_else(|| "AMBIGUOUS".into()),
                    heading.as_deref().unwrap_or("NO_GENERIC_HEADING")
                );
            }
        }
    }
    println!(
        "INDEX_TOTAL\tentries={enum_entries}\tvalues={indexed_rows}\tno_heading={no_heading}\tconflicts={conflicts}"
    );
    for path in std::env::args().skip(1) {
        let source = Source::open(Path::new(&path), EncodingChoice::Auto)?;
        let mut session = WorkspaceSession::new_ephemeral();
        session.tag_store = store.clone();
        session.annotations.right.prefer_native_comments = false;
        let mut counts: BTreeMap<(String, String), usize> = BTreeMap::new();
        let mut files = 0;
        let mut tags = 0;
        let mut mismatches = 0;
        let mut paths = source.paths();
        paths.sort_unstable();
        for inner in paths {
            if !inner.ends_with(".equ") && !inner.ends_with(".qst") && !inner.ends_with(".skl") {
                continue;
            }
            let (Rendered::Text { text, .. } | Rendered::Script { text, .. }) =
                source.render(&inner, DecompileMode::Structured, false)
            else {
                continue;
            };
            files += 1;
            session.selected_path = Some(inner.clone());
            let lines: Vec<String> = text.lines().map(str::to_owned).collect();
            let doc = analyze(&lines, &line_string_states(&lines));
            for sec in &doc.sections {
                if !matches!(
                    sec.norm.as_str(),
                    "equipment type" | "attach type" | "grade" | "type" | "rarity" | "sub type"
                ) {
                    continue;
                }
                tags += 1;
                let Some(value) = section_symbol_value(sec, &lines) else {
                    continue;
                };
                let summary = session
                    .resolve_section_summary(sec, &lines, 80)
                    .unwrap_or_default();
                *counts
                    .entry((format!("[{}] {value}", sec.norm), summary.clone()))
                    .or_default() += 1;
                if sec.norm == "equipment type" {
                    let expected = match value {
                        "[amulet]" => Some("项链"),
                        "[wrist]" => Some("手镯"),
                        "[ring]" => Some("戒指"),
                        "[title name]" => Some("称号"),
                        _ => None,
                    };
                    if expected.is_some_and(|expected| summary != expected) {
                        mismatches += 1;
                        println!("MISMATCH\t{inner}\t{value}\t{summary}");
                    }
                }
                if inner.ends_with("n_brch_ftopaz.equ") {
                    println!(
                        "SCREENSHOT_SAMPLE\t{inner}\t{}\t{value}\t{summary}",
                        sec.norm
                    );
                }
            }
        }
        println!(
            "ARCHIVE\t{path}\tscripts={files}\tfields={tags}\tjewelry_title_mismatches={mismatches}"
        );
        for ((key, summary), count) in counts {
            println!("OCCURRENCE\t{key}\t{summary}\t{count}");
        }
        if mismatches != 0 {
            return Err(format!("{mismatches} incorrect jewelry/title annotations"));
        }
    }
    Ok(())
}

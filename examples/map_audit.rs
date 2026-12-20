// SPDX-License-Identifier: GPL-3.0-only
//! Read-only audit. Pass one or more client roots containing Script.pvf and ImagePacks2.
use arad_forge::core::{
    archive::{DecompileMode, Rendered, Source},
    game_data::{GameIndex, MapPlacement, Reference, Visual},
    media::ImagePackLibrary,
    script::{structure::analyze, syntax::line_string_states},
    text::EncodingChoice,
};
use std::{collections::BTreeMap, path::PathBuf};

#[derive(Default)]
struct Stats {
    blocks: usize,
    rejected: usize,
    records: usize,
    resolved: usize,
    ids: BTreeMap<i32, Reference>,
}

fn main() {
    for (i, root) in std::env::args_os().skip(1).map(PathBuf::from).enumerate() {
        let source = Source::open(&root.join("Script.pvf"), EncodingChoice::Auto).unwrap();
        let packs = ImagePackLibrary::open(&root.join("ImagePacks2"));
        let index = GameIndex::build(&source);
        let mut stats = BTreeMap::<String, Stats>::new();
        let mut maps = 0;
        let mut unreadable = 0;
        for path in source.paths().into_iter().filter(|p| p.ends_with(".map")) {
            maps += 1;
            let (Rendered::Text { text, .. } | Rendered::Script { text, .. }) =
                source.render(&path, DecompileMode::Structured, false)
            else {
                unreadable += 1;
                continue;
            };
            let lines: Vec<_> = text.lines().map(str::to_owned).collect();
            let structure = analyze(&lines, &line_string_states(&lines));
            for section in &structure.sections {
                if !matches!(
                    section.norm.as_str(),
                    "monster"
                        | "monster condition"
                        | "passive object"
                        | "special passive object"
                        | "npc"
                ) {
                    continue;
                }
                let stat = stats.entry(section.norm.clone()).or_default();
                stat.blocks += 1;
                let Some(records) = MapPlacement::parse(&lines, section) else {
                    stat.rejected += 1;
                    eprintln!("{i} rejected {} {path}:{}", section.norm, section.line + 1);
                    continue;
                };
                for record in records {
                    stat.records += 1;
                    let Some(link) = record.reference() else {
                        continue;
                    };
                    if link.target(&index).is_some() {
                        stat.resolved += 1;
                    }
                    stat.ids.entry(link.id).or_insert(link);
                }
            }
        }
        println!(
            "{i} maps={maps} unreadable={unreadable} npks={}",
            packs.as_ref().map_or(0, ImagePackLibrary::npk_count)
        );
        for (tag, stat) in stats {
            let mut animations = 0;
            let mut icons = 0;
            let mut decoded = 0;
            let mut sampled = 0;
            let mut missing = Vec::new();
            for (n, link) in stat.ids.values().enumerate() {
                if link.target(&index).is_none() {
                    missing.push(link.id);
                    continue;
                }
                let view = Visual::for_reference(&source, &index, link);
                if view
                    .rows
                    .iter()
                    .any(|r| r.path.as_ref().is_some_and(|p| p.ends_with(".ani")))
                {
                    animations += 1;
                }
                let frames: Vec<_> = view
                    .rows
                    .iter()
                    .rev()
                    .filter_map(|r| r.icon.as_ref())
                    .collect();
                if !frames.is_empty() {
                    icons += 1;
                    if n.is_multiple_of(stat.ids.len().div_ceil(100))
                        && let Some(packs) = &packs
                    {
                        sampled += 1;
                        if frames.iter().any(|icon| icon.decode(packs).is_some()) {
                            decoded += 1;
                        } else {
                            eprintln!("{i} missing image {tag} {} {frames:?}", link.id);
                        }
                    }
                }
            }
            println!(
                "{i} {tag}: blocks={} rejected={} resolved={}/{} ids={} animations={animations} icons={icons} decoded={decoded}/{sampled} missing={missing:?}",
                stat.blocks,
                stat.rejected,
                stat.resolved,
                stat.records,
                stat.ids.len()
            );
        }
    }
}

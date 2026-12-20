// SPDX-License-Identifier: GPL-3.0-only
//! Explicit local corpus regression. Every listed sample is required; none is silently skipped.
use arad_forge::core::archive::{DecompileMode, Rendered, Source};
use arad_forge::core::catalog::{ArchiveTagIndex, dict::is_plain_script_ext};
use arad_forge::core::text::mixed::{decode_text_file, encode_text_file};
use arad_forge::core::text::{EncodingChoice, TextEncoding};

fn pvf_files(root: &std::path::Path) -> Vec<std::path::PathBuf> {
    fn collect(dir: &std::path::Path, files: &mut Vec<std::path::PathBuf>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            let kind = entry.file_type().unwrap();
            let path = entry.path();
            if kind.is_dir() {
                collect(&path, files);
            } else if kind.is_file()
                && path.extension().is_some_and(|ext| {
                    ext.eq_ignore_ascii_case("pvf")
                        || (ext.eq_ignore_ascii_case("reference")
                            && path.file_stem().is_some_and(|stem| {
                                std::path::Path::new(stem)
                                    .extension()
                                    .is_some_and(|ext| ext.eq_ignore_ascii_case("pvf"))
                            }))
                })
            {
                files.push(path);
            }
        }
    }
    let mut files = Vec::new();
    collect(root, &mut files);
    files.sort();
    assert!(!files.is_empty(), "no PVFs in corpus");
    files
}

#[test]
#[ignore = "requires ARAD_FORGE_PVF_ROOT pointing to a private syntax corpus"]
fn real_pvf_syntax_roundtrips() {
    use arad_forge::core::{
        archive::{classic::compiler::verify_compat_roundtrip, nkpi::decompiler::compile_tokens},
        script::{structure::analyze, syntax::line_string_states},
    };
    use std::collections::BTreeSet;

    let root = std::env::var_os("ARAD_FORGE_PVF_ROOT").expect("corpus root");
    let root = std::path::Path::new(&root);
    let files = pvf_files(root);
    assert!(!files.is_empty(), "syntax corpus contains no PVF archives");
    let mut failed_cases = Vec::new();
    let mut totals = [0; 3];
    for file in &files {
        let label = file.strip_prefix(root).unwrap().display();
        let mut source = match Source::open(file, EncodingChoice::Auto) {
            Ok(source) => source,
            Err(error) => {
                println!("OPEN FAIL {label}: {error}");
                failed_cases.push(label.to_string());
                continue;
            }
        };
        let mut paths = source.paths();
        paths.sort_unstable();
        let mut sample = BTreeSet::new();
        for prefix in ["skill/", "equipment/", "monster/", "itemshop/", "etc/", ""] {
            let candidates: Vec<_> = paths
                .iter()
                .map(String::as_str)
                .filter(|p| {
                    (p.trim_start_matches('/').starts_with(prefix))
                        && (is_plain_script_ext(p) || p.ends_with(".lst"))
                })
                .collect();
            sample.extend(
                candidates
                    .iter()
                    .step_by(candidates.len().div_ceil(12).max(1))
                    .copied(),
            );
        }
        if sample.is_empty() && paths.len() == 1 {
            sample.insert(paths[0].as_str());
        }
        let [mut classic, mut nkpi, mut plain] = [0; 3];
        let mut bad = 0;
        let nkpi_like = matches!(source, Source::Nkpi(_) | Source::Protected(_));
        let codec = source.text_codec();
        for path in sample {
            let raw = source.read_file(path);
            if raw.is_empty() || raw.len() > 256 * 1024 {
                continue;
            }
            let mode = if nkpi_like {
                DecompileMode::NkpiTokens
            } else {
                DecompileMode::Compatible
            };
            let rendered = source.render_bytes(path, &raw, mode, false);
            let result = match (&mut source, rendered) {
                (Source::Classic(pack), Rendered::Script { text, .. }) => {
                    classic += 1;
                    verify_compat_roundtrip(&mut pack.strtable, &raw, &text).map_err(|errors| {
                        errors
                            .iter()
                            .take(5)
                            .map(|(line, message)| format!("line {line}: {message}"))
                            .collect::<Vec<_>>()
                            .join("; ")
                    })
                }
                (Source::Nkpi(pack), Rendered::Script { text, .. }) => {
                    nkpi += 1;
                    compile_tokens(&text, |id| pack.is_valid_string_id(id))
                        .map_err(|error| format!("{error:?}"))
                        .and_then(|bytes| {
                            (bytes == raw)
                                .then_some(())
                                .ok_or_else(|| "token bytes differ".into())
                        })
                }
                (Source::Protected(pack), Rendered::Script { text, .. }) => {
                    nkpi += 1;
                    compile_tokens(&text, |id| pack.is_valid_string_id(id))
                        .map_err(|error| format!("{error:?}"))
                        .and_then(|bytes| {
                            (bytes == raw)
                                .then_some(())
                                .ok_or_else(|| "token bytes differ".into())
                        })
                }
                (
                    _,
                    Rendered::Text {
                        text,
                        lossless,
                        note,
                    },
                ) if !text.is_empty() => {
                    plain += 1;
                    let lines: Vec<_> = text.lines().collect();
                    let _ = analyze(&lines, &line_string_states(&lines));
                    if lossless && !nkpi_like && note.is_none() {
                        encode_text_file(path, &text, codec, &raw).and_then(|bytes| {
                            (bytes == raw)
                                .then_some(())
                                .ok_or_else(|| "text bytes differ".into())
                        })
                    } else {
                        Ok(())
                    }
                }
                _ => continue,
            };
            if let Err(error) = result {
                if bad < 32 {
                    println!("  SYNTAX FAIL {path}: {error}");
                }
                bad += 1;
            }
        }
        for (total, count) in totals.iter_mut().zip([classic, nkpi, plain]) {
            *total += count;
        }
        println!(
            "SYNTAX {label}: {} entries={} classic={classic} nkpi={nkpi} plain={plain} failed={bad}",
            source.kind_label(),
            source.file_count()
        );
        if bad > 0 || classic + nkpi + plain == 0 {
            failed_cases.push(label.to_string());
        }
    }
    println!(
        "SYNTAX CORPUS: archives={} exceptions={} classic={} nkpi={} plain={}",
        files.len(),
        failed_cases.len(),
        totals[0],
        totals[1],
        totals[2]
    );
    assert!(failed_cases.is_empty(), "{}", failed_cases.join("\n"));
}

#[test]
#[ignore = "requires ARAD_FORGE_PVF_ROOT, optionally ARAD_FORGE_EXTRA_PVFS"]
fn real_quest_and_shop_scripts() {
    use arad_forge::{
        core::{
            game_data::{
                ConditionKind, Detail, Document, GameIndex, QuestConditionData, QuestEdit,
                Reference, ReferenceKind, View,
            },
            script::{
                structure::analyze,
                syntax::{TokenKind, line_string_states, tokenize_line},
            },
        },
        service::WorkspaceSession,
    };
    let root = std::path::PathBuf::from(std::env::var_os("ARAD_FORGE_PVF_ROOT").unwrap());
    let mut files = pvf_files(&root);
    if let Some(extra) = std::env::var_os("ARAD_FORGE_EXTRA_PVFS") {
        files.extend(std::env::split_paths(&extra));
    }
    let mut errors = Vec::new();
    for (case, file) in files.iter().enumerate() {
        let source = Source::open(file, EncodingChoice::Auto).unwrap();
        let index = GameIndex::build(&source);
        let mut update = None;
        let mut drop_sample = None;
        let mut cond_sample = None;
        let mut partial = 0;
        let mut links = 0;
        let mut outlined = 0;
        let mut misplaced_items = 0;
        let mut loaded = [0; 3];
        let mut counts = [0; 3];
        for (slot, view, entries) in [
            (0, View::Quest, &index.quests),
            (1, View::Shop, &index.shops),
            (2, View::Item, &index.items),
        ] {
            let stride = if slot == 2 {
                entries.len().div_ceil(64).max(1)
            } else {
                1
            };
            for e in entries.iter().step_by(stride) {
                let path = &e.path;
                if source.entry_size(path) == Some(0) {
                    continue;
                }
                counts[slot] += 1;
                let doc = match Document::load(&source, path, view) {
                    Ok(doc) => doc,
                    Err(err) => {
                        if counts[slot] - loaded[slot] <= 3 {
                            eprintln!("case={case} {path} {err}");
                        }
                        // A damaged directory can point a quest at equipment data.
                        // Report it separately; never silently tolerate other failures.
                        if view == View::Quest
                            && let Rendered::Script { text, .. } | Rendered::Text { text, .. } =
                                source.render(path, DecompileMode::Compatible, false)
                            && ["[attach type]", "[usable job]", "[icon]"]
                                .iter()
                                .all(|tag| text.lines().any(|l| l.trim_start().starts_with(tag)))
                            && !text.contains("[npc index]")
                        {
                            misplaced_items += 1;
                        }
                        continue;
                    }
                };
                loaded[slot] += 1;
                let Detail::Quest(q) = &doc.detail else {
                    continue;
                };
                partial += usize::from(q.partial);
                if update.is_none()
                    && doc.editable
                    && let Some(f) = q
                        .fields
                        .iter()
                        .find(|f| f.label == "接取 NPC" && f.value != "1")
                {
                    update = Some((path.clone(), f.clone()));
                }
                if drop_sample.is_none() && doc.editable && q.drops.iter().any(|d| d.rate < 100) {
                    drop_sample = Some(path.clone());
                }
                if cond_sample.is_none()
                    && doc.editable
                    && q.condition.editable
                    && q.condition.kind == ConditionKind::Seeking
                    && matches!(&q.condition.data, QuestConditionData::Seeking(g) if !g.is_empty())
                {
                    cond_sample = Some(path.clone());
                }
                if q.items.is_empty() || outlined == 24 {
                    continue;
                }
                let raw = source.read_file(path);
                let text = match source.render_bytes(path, &raw, DecompileMode::Structured, false) {
                    Rendered::Script { text, .. } | Rendered::Text { text, .. } => text,
                    _ => panic!("case={case}: {path} not rendered"),
                };
                let lines: Vec<String> = text.lines().map(str::to_owned).collect();
                let states = line_string_states(&lines);
                let outline = analyze(&lines, &states);
                for (i, line) in lines.iter().enumerate() {
                    for token in tokenize_line(line, states[i]).0 {
                        if token.kind == TokenKind::Number
                            && let Some(link) =
                                Reference::at(&lines, &outline.sections, i, token.range.start)
                            && matches!(
                                link.kind,
                                ReferenceKind::QuestRequired
                                    | ReferenceKind::QuestDrop
                                    | ReferenceKind::QuestReward
                            )
                        {
                            assert!(
                                q.items.iter().any(|(id, _)| *id == link.id),
                                "case={case}: {path} line {i} {link:?}"
                            );
                            links += 1;
                        }
                    }
                }
                outlined += 1;
            }
        }
        if counts[1..] != loaded[1..]
            || counts[0] != loaded[0] + misplaced_items
            || (counts[0] != 0 && loaded[0] == 0)
            || (outlined > 0 && links == 0)
        {
            errors.push(case);
        }
        let edited = update.is_some();
        let mut struct_edited = false;
        if update.is_some() || drop_sample.is_some() || cond_sample.is_some() {
            let mut session = WorkspaceSession::for_cli(source, false);
            let shared = session.source_clone().unwrap();
            if let Some((path, field)) = update {
                let before = shared.read().unwrap().read_file(&path);
                let doc = Document::load(&shared.read().unwrap(), &path, View::Quest).unwrap();
                session
                    .apply_visual_fields(&doc, &[(&field, "1")], None)
                    .unwrap();
                let changed = Document::load(&shared.read().unwrap(), &path, View::Quest).unwrap();
                assert!(
                    matches!(changed.detail, Detail::Quest(q) if q.fields.iter().any(|f| f.label == field.label && f.value == "1"))
                );
                session.checkout_history(0).unwrap();
                assert_eq!(shared.read().unwrap().read_file(&path), before);
            }
            if let Some(dp) = drop_sample {
                let before_dp = shared.read().unwrap().read_file(&dp);
                let dp_doc = Document::load(&shared.read().unwrap(), &dp, View::Quest).unwrap();
                session
                    .apply_quest_edit(&dp_doc, &QuestEdit::SetAllDropRates(100))
                    .unwrap();
                let after_dp = Document::load(&shared.read().unwrap(), &dp, View::Quest).unwrap();
                assert!(
                    matches!(after_dp.detail, Detail::Quest(q) if q.drops.iter().all(|d| d.rate == 100)),
                    "case={case} {dp}: drop rates not updated to 100"
                );
                session.checkout_history(0).unwrap();
                assert_eq!(shared.read().unwrap().read_file(&dp), before_dp);
                struct_edited = true;
            }
            if let Some(cp) = cond_sample {
                let before_cp = shared.read().unwrap().read_file(&cp);
                let cp_doc = Document::load(&shared.read().unwrap(), &cp, View::Quest).unwrap();
                let Detail::Quest(ref q) = cp_doc.detail else {
                    unreachable!()
                };
                if let QuestConditionData::Seeking(goals) = &q.condition.data {
                    let mut next = goals.clone();
                    next[0].count = if next[0].count == 1 { 2 } else { 1 };
                    let expected = next[0].count;
                    session
                        .apply_quest_edit(
                            &cp_doc,
                            &QuestEdit::SetCondition {
                                kind: ConditionKind::Seeking,
                                sub_type: q.condition.sub_type,
                                data: QuestConditionData::Seeking(next),
                            },
                        )
                        .unwrap();
                    let after_cp =
                        Document::load(&shared.read().unwrap(), &cp, View::Quest).unwrap();
                    assert!(
                        matches!(
                            after_cp.detail,
                            Detail::Quest(q2)
                                if matches!(&q2.condition.data, QuestConditionData::Seeking(g) if g[0].count == expected)
                        ),
                        "case={case} {cp}: seeking goal count not updated"
                    );
                    session.checkout_history(0).unwrap();
                    assert_eq!(shared.read().unwrap().read_file(&cp), before_cp);
                    struct_edited = true;
                }
            }
        }
        println!(
            "case={case} loaded={loaded:?} sampled={counts:?} registered={} partial={partial} outlines={outlined} links={links} edit={edited} struct_edit={struct_edited} misplaced_items={misplaced_items}",
            index.quests.iter().filter(|e| e.listed).count()
        );
    }
    assert!(errors.is_empty(), "missing coverage in {errors:?}");
}

#[test]
#[ignore = "requires ARAD_FORGE_PVF_ROOT pointing to a private corpus directory"]
fn real_ui_control_scripts() {
    use arad_forge::core::script::{structure, syntax, ui_controls};
    use std::collections::BTreeMap;

    let root = std::path::PathBuf::from(std::env::var_os("ARAD_FORGE_PVF_ROOT").unwrap());
    let files = pvf_files(&root);
    let mut failures = Vec::new();
    let mut totals = (0, 0, 0);
    let mut unresolved = BTreeMap::new();
    for (case, file) in files.iter().enumerate() {
        let label = file.strip_prefix(&root).unwrap().display();
        let source = match Source::open(file, EncodingChoice::Auto) {
            Ok(source) => source,
            Err(error) => {
                failures.push(format!("{case:02} {label}: {error}"));
                continue;
            }
        };
        let mut scripts = 0;
        let mut blocks = 0;
        let mut images = 0;
        let mut previews = 0;
        for path in source
            .paths()
            .into_iter()
            .filter(|p| p.ends_with(".ui") || p.starts_with("ui/"))
        {
            let text = match source.render(&path, DecompileMode::Structured, false) {
                Rendered::Text { text, .. } | Rendered::Script { text, .. } => text,
                _ => continue,
            };
            scripts += 1;
            let lines: Vec<_> = text.lines().map(str::to_owned).collect();
            let structure = structure::analyze(&lines, &syntax::line_string_states(&lines));
            for section in structure
                .sections
                .iter()
                .filter(|s| s.norm == "ui controls")
            {
                let start = section.line + 1;
                let end = section.close.as_ref().map_or(section.end_line + 1, |c| c.0);
                let body = &lines[start..end];
                blocks += 1;
                if !body
                    .iter()
                    .any(|line| line.to_ascii_lowercase().contains(".img"))
                {
                    continue;
                }
                images += 1;
                let kind = body
                    .iter()
                    .find_map(|line| {
                        let trimmed = line.trim_start().trim_start_matches('`');
                        let tag = trimmed.strip_prefix('[')?.split_once(']')?.0;
                        Some(tag.to_ascii_lowercase())
                    })
                    .unwrap_or_default();
                let refs = ui_controls::image_refs(body, start);
                let mut has_frame = false;
                for image in refs.iter().flatten() {
                    let token = &lines[image.operand.line][image.operand.range.clone()];
                    assert_eq!(token.trim_matches('`').trim(), image.path);
                    let count = &lines[image.count_operand.line][image.count_operand.range.clone()];
                    assert!(count.parse::<usize>().unwrap() >= image.frames.len());
                    for (index, operand) in &image.frames {
                        let token = &lines[operand.line][operand.range.clone()];
                        assert_eq!(token.parse(), Ok(*index));
                        assert_ne!(operand, &image.count_operand);
                    }
                    has_frame |= !image.frames.is_empty();
                }
                if has_frame {
                    previews += 1;
                } else {
                    if matches!(kind.as_str(), "image" | "numberset" | "radiobutton") {
                        println!(
                            "  UI without a frame: {case:02} {path}:{} [{}] {}",
                            start + 1,
                            kind,
                            body.join(" ")
                        );
                    }
                    *unresolved.entry((kind, refs.is_some())).or_insert(0) += 1;
                }
            }
        }
        totals.0 += blocks;
        totals.1 += images;
        totals.2 += previews;
        println!(
            "UI {case:02} {label}: {} scripts={scripts} controls={blocks} img_controls={images} previewable={previews}",
            source.kind_label()
        );
    }
    println!(
        "UI corpus: {} attempted, {} failed, {} controls, {} with IMG text, {} with frame previews",
        files.len(),
        failures.len(),
        totals.0,
        totals.1,
        totals.2,
    );
    println!("Without a preview (control type, parsed header): {unresolved:?}");
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
#[ignore = "requires ARAD_FORGE_PVF_ROOT pointing to a private corpus directory"]
fn real_world_drop_corpus() {
    use arad_forge::core::game_data::{Detail, Document, GameIndex, View};
    use std::{
        collections::{BTreeMap, HashSet},
        path::PathBuf,
    };

    let root = PathBuf::from(std::env::var_os("ARAD_FORGE_PVF_ROOT").expect("corpus root"));
    let mut dialects = BTreeMap::new();
    let mut failures = Vec::new();
    let mut tables = 0;
    let mut archives_with_tables = 0;
    let mut empty = 0;
    let mut edits = 0;
    let mut saved_dialects = HashSet::new();
    let files = pvf_files(&root);
    for (case, file) in files.iter().enumerate() {
        let label = file.strip_prefix(&root).unwrap().display();
        let mut tested = 0;
        let edit_count = edits;
        let run = std::panic::catch_unwind(std::panic::AssertUnwindSafe(
            || -> Result<(), String> {
                let source = Source::open(file, EncodingChoice::Auto)?;
                let dialect = source.kind_label();
                *dialects.entry(dialect).or_insert(0) += 1;
                let index = GameIndex::build(&source);
                let mut expected: Vec<_> = source
                    .paths()
                    .into_iter()
                    .filter(|path| {
                        let name = path.rsplit('/').next().unwrap();
                        name.contains("worlddrop") && name.ends_with(".etc")
                    })
                    .collect();
                expected.sort_unstable_by_key(|path| (path != "etc/worlddrop.etc", path.clone()));
                assert_eq!(index.drops, expected, "world-drop discovery");
                let mut editable = None;
                let mut ids = HashSet::new();
                let mut rows = 0;
                for path in &index.drops {
                    let doc = Document::load(&source, path, View::Drops)
                        .map_err(|error| format!("{path}: {error}"))?;
                    let Detail::Drops(table) = &doc.detail else {
                        unreachable!()
                    };
                    assert_eq!(table.skipped_records, 0, "{path}");
                    assert!(!table.bands.is_empty(), "{path}");
                    let count = table
                        .bands
                        .iter()
                        .map(|band| band.items.len())
                        .sum::<usize>();
                    ids.extend(
                        table
                            .bands
                            .iter()
                            .flat_map(|band| band.items.iter().map(|&(id, _)| id))
                            .filter(|&id| id > 0),
                    );
                    rows += count;
                    empty += usize::from(count == 0);
                    tested += 1;
                    if doc.editable && table.can_append() && editable.is_none() {
                        editable = Some(doc);
                    }
                }
                let indexed = ids.iter().filter(|&&id| index.item(id).is_some()).count();
                let icons = ids
                    .iter()
                    .filter_map(|&id| index.item(id))
                    .filter(|entry| Document::item_icon(&source, &entry.path).is_some())
                    .count();
                if let Some(doc) = editable {
                    let save = saved_dialects.insert(dialect);
                    check_drop_edits(source, doc, save)?;
                    edits += 1;
                }
                println!(
                    "DROP PASS {case:02} {label}: {dialect} tables={tested} rows={rows} distinct_ids={} indexed={indexed} icon_refs={icons} edit={}",
                    ids.len(),
                    edits > edit_count
                );
                Ok(())
            },
        ));
        match run {
            Ok(Ok(())) => {
                archives_with_tables += usize::from(tested > 0);
                tables += tested;
            }
            Ok(Err(error)) => failures.push(format!("{case:02} {label}: {error}")),
            Err(_) => failures.push(format!("{case:02} {label}: assertion failed")),
        }
    }
    println!(
        "World-drop corpus: {} attempted, {} with tables, {tables} tables ({empty} empty), {edits} edited, {} formats saved; {dialects:?}",
        files.len(),
        archives_with_tables,
        saved_dialects.len()
    );
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

fn check_drop_edits(
    source: Source,
    doc: arad_forge::core::game_data::Document,
    save: bool,
) -> Result<(), String> {
    use arad_forge::{
        core::game_data::{Detail, Document, DropEdit, View},
        service::WorkspaceSession,
    };
    use std::sync::atomic::AtomicU32;

    let mut session = WorkspaceSession::new_ephemeral();
    session.load_source_sync(source);
    let shared = session.source_clone().unwrap();
    let path = doc.path.clone();
    let Detail::Drops(table) = &doc.detail else {
        unreachable!()
    };
    let band = table.bands.len();
    let load = || Document::load(&shared.read().unwrap(), &path, View::Drops);
    let read = || shared.read().unwrap().read_file(&path);
    let original = read();
    session.apply_drop_edit(
        &doc,
        DropEdit::InsertBand {
            first: false,
            level: 300,
            gate: 50,
        },
    )?;
    assert!(
        session
            .apply_drop_edit(&doc, DropEdit::RemoveBand { band: 0 })
            .is_err()
    );
    session.apply_drop_edit(
        &load()?,
        DropEdit::UpdateBand {
            band,
            level: 301,
            gate: 75,
        },
    )?;
    session.apply_drop_edit(
        &load()?,
        DropEdit::SetItem {
            band,
            item: None,
            id: 101,
            weight: 99,
        },
    )?;
    session.apply_drop_edit(
        &load()?,
        DropEdit::SetItem {
            band,
            item: Some(0),
            id: 102,
            weight: 100,
        },
    )?;
    let Detail::Drops(added) = load()?.detail else {
        unreachable!()
    };
    assert_eq!(added.bands.len(), band + 1);
    assert_eq!((added.bands[band].level, added.bands[band].gate), (301, 75));
    assert_eq!(added.bands[band].items, [(102, 100)]);
    let changed = read();
    if save {
        let dest =
            std::env::temp_dir().join(format!("arad-forge-world-drop-{}.pvf", std::process::id()));
        let round_trip = (|| -> Result<_, String> {
            shared.write().unwrap().save(&dest, &AtomicU32::new(0))?;
            let reopened = Source::open(&dest, EncodingChoice::Auto)?;
            assert_eq!(reopened.read_file(&path), changed);
            Ok(())
        })();
        if dest.is_file() {
            std::fs::remove_file(&dest).unwrap();
        }
        round_trip?;
    }
    session.apply_drop_edit(&load()?, DropEdit::RemoveItem { band, item: 0 })?;
    let Detail::Drops(without_item) = load()?.detail else {
        unreachable!()
    };
    assert!(without_item.bands[band].items.is_empty());
    session.apply_drop_edit(&load()?, DropEdit::RemoveBand { band })?;
    let Detail::Drops(without_band) = load()?.detail else {
        unreachable!()
    };
    assert_eq!(without_band.bands.len(), band);
    session.checkout_history(0)?;
    assert_eq!(read(), original);
    session.checkout_history(4)?;
    assert_eq!(read(), changed);
    Ok(())
}

#[test]
#[ignore = "requires ARAD_FORGE_DROP_CLIENTS listing client roots with Script.pvf and ImagePacks2"]
fn real_world_drop_client_icons() {
    use arad_forge::core::{
        archive::npk::{NpkArchive, normalize_img_path},
        game_data::{Detail, Document, GameIndex, View},
        media::ImagePackLibrary,
    };
    use std::collections::{BTreeMap, HashMap, HashSet};

    let roots = std::env::var_os("ARAD_FORGE_DROP_CLIENTS").expect("client roots");
    let fallback = std::env::var_os("ARAD_FORGE_DROP_CLIENT_PACKS");
    let mut failures = Vec::new();
    for (client, root) in std::env::split_paths(&roots).enumerate() {
        let path = root.join("Script.pvf");
        let source = match Source::open(&path, EncodingChoice::Auto) {
            Ok(source) => source,
            Err(error) => {
                failures.push(format!("{}: {error}", path.display()));
                continue;
            }
        };
        let index = GameIndex::build(&source);
        let mount = || {
            ImagePackLibrary::discover_near(&path).or_else(|| {
                let configured = fallback.as_ref().filter(|_| client == 0)?;
                ImagePackLibrary::open(std::path::Path::new(configured))
            })
        };
        let Some(packs) = mount() else {
            failures.push(format!("{}: no readable ImagePacks2", root.display()));
            continue;
        };
        let indexed_packs = mount().unwrap();
        assert!(
            !indexed_packs.search_img_paths("", 1).is_empty(),
            "empty NPK index"
        );
        let mut img_paths = HashSet::new();
        let mut indexed_npks = 0;
        for entry in std::fs::read_dir(packs.root()).unwrap() {
            let path = entry.unwrap().path();
            if path.is_file()
                && path
                    .extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("npk"))
            {
                match NpkArchive::read_index_only(&path) {
                    Ok(entries) => {
                        indexed_npks += 1;
                        img_paths.extend(
                            entries
                                .into_iter()
                                .filter(|entry| {
                                    entry.size != 0 && entry.path_lower.ends_with(".img")
                                })
                                .map(|entry| entry.path_lower),
                        );
                    }
                    Err(error) => println!("  unreadable NPK index {}: {error}", path.display()),
                }
            }
        }
        let mut ids = BTreeMap::new();
        for path in &index.drops {
            let doc = Document::load(&source, path, View::Drops).unwrap();
            let Detail::Drops(table) = doc.detail else {
                unreachable!()
            };
            for &(id, _) in table.bands.iter().flat_map(|band| &band.items) {
                *ids.entry(id).or_insert(0) += 1;
            }
        }
        let mut icons = HashMap::new();
        let mut versions = BTreeMap::new();
        let mut counts = BTreeMap::new();
        let row_count = ids.values().sum::<usize>();
        let item_count = ids.keys().filter(|&&id| id > 0).count();
        let mut drawable_rows = 0;
        for (id, rows) in ids.into_iter().filter(|&(id, _)| id > 0) {
            let Some(entry) = index.item(id) else {
                *counts.entry("unindexed").or_insert(0) += 1;
                println!("  no item list entry for drop ID {id}");
                continue;
            };
            let Some(mut icon) = Document::item_icon(&source, &entry.path) else {
                *counts.entry("no_icon").or_insert(0) += 1;
                continue;
            };
            if let Some(path) = normalize_img_path(&icon.path) {
                icon.path = path;
            }
            if let Some(&drawable) = icons.get(&icon) {
                if drawable {
                    drawable_rows += rows;
                }
                continue;
            }
            let outcome = packs.decode_img_frame(&icon.path, icon.frame, true);
            if let Ok(cold) = &outcome {
                match indexed_packs.decode_img_frame(&icon.path, icon.frame, true) {
                    Ok(warm)
                        if warm.requested_frame == cold.requested_frame
                            && warm.image.width == cold.image.width
                            && warm.image.height == cold.image.height
                            && warm.image.rgba == cold.image.rgba => {}
                    other => {
                        let count = counts.entry("changed_after_index").or_insert(0);
                        if *count < 5 {
                            println!(
                                "  changed after indexing: {id} {:?} in {} -> {}",
                                icon,
                                cold.npk_name,
                                other.map(|image| image.npk_name).unwrap_or_else(|err| err)
                            );
                        }
                        *count += 1;
                    }
                }
            }
            let (status, detail) = match outcome {
                Ok(decoded) if decoded.requested_frame != icon.frame => (
                    "out_of_range",
                    format!(
                        "{} {:?} has {} frames",
                        decoded.npk_name, decoded.version, decoded.total_frames
                    ),
                ),
                Ok(decoded)
                    if decoded
                        .image
                        .rgba
                        .as_chunks::<4>()
                        .0
                        .iter()
                        .all(|pixel| pixel[3] == 0) =>
                {
                    (
                        "transparent",
                        format!("{} {:?}", decoded.npk_name, decoded.version),
                    )
                }
                Ok(decoded) => {
                    *versions
                        .entry(format!("{:?}", decoded.version))
                        .or_insert(0) += 1;
                    ("ok", String::new())
                }
                Err(error) if error.contains("未找到") => ("missing_img", error),
                Err(error) => ("decode_error", error),
            };
            let count = counts.entry(status).or_insert(0);
            if status != "ok" && *count < 5 {
                println!("  {status} {id}, {}, {:?}: {detail}", entry.path, icon);
            }
            *count += 1;
            let drawable = status == "ok";
            icons.insert(icon, drawable);
            if drawable {
                drawable_rows += rows;
            }
        }
        println!(
            "ICONS {} tables={} rows={row_count} drawable_rows={drawable_rows} item_ids={item_count} npk_indices={indexed_npks}/{} img_paths={} {counts:?} {versions:?}",
            root.display(),
            index.drops.len(),
            packs.npk_count(),
            img_paths.len()
        );
        if indexed_npks != packs.npk_count() {
            failures.push(format!("{}: unreadable NPK headers", root.display()));
        }
        if counts.get("ok").copied().unwrap_or(0) == 0
            || [
                "changed_after_index",
                "out_of_range",
                "missing_img",
                "decode_error",
            ]
            .iter()
            .any(|status| counts.contains_key(status))
        {
            failures.push(format!(
                "{}: unresolved exact icon frames {counts:?}",
                root.display()
            ));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
#[ignore = "requires ARAD_FORGE_PVF_ROOT pointing to a private corpus directory"]
fn real_recursive_pvf_smoke() {
    use std::{fs, path::PathBuf, sync::atomic::AtomicU32};

    use arad_forge::{
        core::{
            archive::{SearchKind, SearchRequest},
            game_data::{Detail, Document, GameIndex, View},
        },
        service::WorkspaceSession,
    };

    let root = PathBuf::from(std::env::var_os("ARAD_FORGE_PVF_ROOT").expect("corpus root"));
    let files = pvf_files(&root);
    let output = std::env::temp_dir().join(format!("arad-forge-pvf-smoke-{}", std::process::id()));
    fs::create_dir_all(&output).unwrap();
    let mut failed = Vec::new();
    for (case, file) in files.iter().enumerate() {
        let label = file.strip_prefix(&root).unwrap().display();
        let dest = output.join(format!("{case}.pvf"));
        let run = std::panic::catch_unwind(|| -> Result<(), String> {
            let source = Source::open(file, EncodingChoice::Auto)?;
            let mut paths = source.paths();
            paths.sort_unstable();
            assert_eq!(paths.len(), source.file_count());
            let probe = paths
                .iter()
                .find(|path| source.entry_size(path).is_some_and(|size| size > 0))
                .expect("archive has no readable entry");
            let verified = source.verify();
            if verified.supported {
                assert_eq!(verified.bad_count, 0, "{label}: PVF checksum failures");
            }
            let indexed = GameIndex::build(&source);
            let outcome = source.search(&SearchRequest {
                kind: SearchKind::Path,
                keyword: probe.clone(),
                start_match: true,
                use_like: false,
                max: 30,
            });
            assert!(outcome.hits.iter().any(|hit| hit.path == *probe));
            let mut rendered = 0;
            for prefix in ["skill/", "equipment/", "monster/", "itemshop/", "etc/", ""] {
                for path in paths.iter().filter(|p| p.starts_with(prefix)).take(12) {
                    let raw = source.read_file(path);
                    if raw.is_empty() {
                        continue;
                    }
                    for mode in [DecompileMode::Compatible, DecompileMode::Structured] {
                        match source.render_bytes(path, &raw, mode, false) {
                            Rendered::Text { text, .. } | Rendered::Script { text, .. } => {
                                rendered += usize::from(!text.is_empty());
                            }
                            _ => {}
                        }
                    }
                }
            }
            let documents = indexed
                .shops
                .iter()
                .take(8)
                .map(|e| (e.path.as_str(), View::Shop))
                .chain(
                    indexed
                        .drops
                        .iter()
                        .take(8)
                        .map(|p| (p.as_str(), View::Drops)),
                )
                .chain(indexed.skills.iter().flat_map(|group| {
                    group
                        .skills
                        .iter()
                        .take(3)
                        .map(|e| (e.path.as_str(), View::Skill))
                        .chain(group.trees.iter().take(2).map(|p| (p.as_str(), View::Tree)))
                }))
                .chain(
                    indexed
                        .items
                        .iter()
                        .take(8)
                        .map(|e| (e.path.as_str(), View::Item)),
                )
                .filter(|(p, view)| Document::load(&source, p, *view).is_ok())
                .count();
            let mut cash_counts = (0, 0, 0);
            let mut update = None;
            for entry in &indexed.cash_shops {
                let doc = match Document::load(&source, &entry.path, View::CashShop) {
                    Ok(doc) => doc,
                    Err(error) => {
                        cash_counts.0 += 1;
                        println!(
                            "  unreadable cash file: {} ({} bytes): {error}",
                            entry.path,
                            source.entry_size(&entry.path).unwrap_or_default(),
                        );
                        continue;
                    }
                };
                let Detail::CashShop(shop) = &doc.detail else {
                    unreachable!();
                };
                for section in &shop.sections {
                    let Some(products) = &section.products else {
                        cash_counts.1 += 1;
                        println!(
                            "  unrecognized cash section: {} [{}]",
                            entry.path, section.tag
                        );
                        continue;
                    };
                    cash_counts.2 += products.len();
                    if doc.editable
                        && update.is_none()
                        && let Some(field) = products
                            .iter()
                            .find_map(|p| p.fields.iter().find(|field| field.label == "点券价格"))
                    {
                        update = Some((entry.path.clone(), field.clone()));
                    }
                }
            }
            let writable = source.can_edit();
            let mut saved = false;
            let mut edited = false;
            if writable {
                let mut session = WorkspaceSession::new_ephemeral();
                session.load_source_sync(source);
                let shared = session.source_clone().unwrap();
                if let Some((path, field)) = update {
                    let original = shared.read().unwrap().read_file(&path);
                    let doc = Document::load(&shared.read().unwrap(), &path, View::CashShop)?;
                    let value = if field.value == "1" { "2" } else { "1" };
                    session.apply_visual_fields(&doc, &[(&field, value)], None)?;
                    let changed = shared.read().unwrap().read_file(&path);
                    assert_ne!(changed, original);
                    session.checkout_history(0)?;
                    assert_eq!(shared.read().unwrap().read_file(&path), original);
                    session.checkout_history(1)?;
                    assert_eq!(shared.read().unwrap().read_file(&path), changed);
                    edited = true;
                    shared.write().unwrap().save(&dest, &AtomicU32::new(0))?;
                    let reopened = Source::open(&dest, EncodingChoice::Auto)?;
                    assert_eq!(reopened.read_file(&path), changed);
                    assert_eq!(
                        Source::open(file, EncodingChoice::Auto)?.read_file(&path),
                        original
                    );
                } else {
                    let mut source = shared.write().unwrap();
                    let original = source.read_file(probe);
                    source.save(&dest, &AtomicU32::new(0))?;
                    let reopened = Source::open(&dest, EncodingChoice::Auto)?;
                    assert_eq!(reopened.read_file(probe), original);
                }
                let mut reopened_paths = Source::open(&dest, EncodingChoice::Auto)?.paths();
                reopened_paths.sort_unstable();
                assert_eq!(reopened_paths, paths);
                saved = true;
            }
            assert_eq!(cash_counts.0, 0, "{label}: unreadable cash shop scripts");
            assert_eq!(cash_counts.1, 0, "{label}: unverified cash shop sections");
            println!(
                "PASS {case:02} {label}: entries={} verify={}/{} rendered={rendered} visual={documents} cash_files={} cash_read_errors={} unknown_sections={} products={} edit={edited} save={saved}",
                paths.len(),
                verified.supported,
                verified.bad_count,
                indexed.cash_shops.len(),
                cash_counts.0,
                cash_counts.1,
                cash_counts.2,
            );
            Ok(())
        });
        if dest.exists() {
            fs::remove_file(&dest).unwrap();
        }
        match run {
            Ok(Ok(())) => {}
            Ok(Err(error)) => failed.push(format!("{case:02} {label}: {error}")),
            Err(_) => failed.push(format!("{case:02} {label}: assertion failed")),
        }
    }
    fs::remove_dir(output).unwrap();
    println!("Corpus: {} attempted, {} failed", files.len(), failed.len());
    assert!(failed.is_empty(), "{}", failed.join("\n"));
}

#[test]
#[ignore = "requires eight local PVF corpus files"]
fn real_eight_pvf_review_matrix() {
    let cases = [
        "CN70", "JPS2", "CNS4", "JPNKPI", "US60-CN", "US23", "TW", "KRS2A5",
    ];
    for label in cases {
        let path = super::fixtures::local_corpus_path(label);
        assert!(path.is_file(), "missing required corpus: {label}");
        let started = std::time::Instant::now();
        let src =
            Source::open(&path, EncodingChoice::Auto).unwrap_or_else(|e| panic!("{label}: {e}"));
        let paths = src.paths();
        assert!(!paths.is_empty());
        let tags = ArchiveTagIndex::build(&src);
        assert!(!tags.present_tags.is_empty(), "{label}: no tags");
        let mut rendered = 0;
        let mut named = 0;
        let mut roundtrips = 0;
        let mut symbols = 0;
        let mut ordered = paths.clone();
        ordered.sort_unstable();
        for prefix in ["skill/", "equipment/", "monster/", "itemshop/", "creature/"] {
            for p in ordered
                .iter()
                .filter(|p| p.starts_with(prefix) && is_plain_script_ext(p))
                .take(16)
            {
                if let Some(name) = src.script_name(p) {
                    assert!(
                        !name.contains('\u{FFFD}'),
                        "{label}: invalid name: {p}: {name}"
                    );
                    named += 1;
                }
                let view = src.render(p, DecompileMode::Structured, false);
                if let Rendered::Text { text, .. } | Rendered::Script { text, .. } = view {
                    assert!(!text.is_empty(), "{label}: empty rendering: {p}");
                    rendered += 1;
                }
            }
        }
        if let Source::Classic(pack) = &src {
            if label == "TW" {
                assert_eq!(pack.encoding, TextEncoding::TW);
            }
            let mut plain_indices: Vec<usize> = pack
                .files
                .iter()
                .enumerate()
                .filter(|(i, f)| {
                    f.data_len > 0
                        && f.data_len <= 512 * 1024
                        && (is_plain_script_ext(&f.normalized_key())
                            || f.normalized_key().ends_with(".str"))
                        && !pack.is_file_script(*i)
                        && pack.has_plain_text_prefix(*i)
                })
                .map(|(i, _)| i)
                .collect();
            plain_indices.sort_by_key(|&i| pack.files[i].normalized_key());
            let stride = (plain_indices.len() / 100).max(1);
            for &i in plain_indices.iter().step_by(stride).take(100) {
                let p = pack.files[i].normalized_key();
                let raw = pack.file_data(i);
                let decoded = decode_text_file(&p, &raw, pack.text_codec());
                assert!(decoded.roundtrip_ok, "{label}: not lossless: {p}");
                assert_eq!(
                    encode_text_file(&p, &decoded.text, pack.text_codec(), &raw)
                        .unwrap()
                        .as_slice(),
                    raw.as_ref(),
                    "{label}: {p}"
                );
                symbols += raw
                    .windows(2)
                    .filter(|w| (0xA5..=0xA9).contains(&w[0]) && (0xA1..=0xFE).contains(&w[1]))
                    .count();
                roundtrips += 1;
            }
            println!(
                "{label}: encoding={:?}, comment={:?}, plain_candidates={}",
                pack.encoding,
                pack.comment_encoding,
                plain_indices.len()
            );
        }
        assert!(
            rendered > 0 && named > 0,
            "{label}: no rendered/named scripts"
        );
        println!(
            "{label}: entries={}, tags={}, native_tags={}, rendered={rendered}, named={named}, byte_roundtrips={roundtrips}, overlapping_symbol_pairs={symbols}, elapsed_ms={}",
            paths.len(),
            tags.present_tags.len(),
            tags.native_comments.len(),
            started.elapsed().as_millis()
        );
    }
}

#[test]
#[ignore = "requires ARAD_FORGE_PVF_ROOT, optionally ARAD_FORGE_EXTRA_PVFS"]
fn real_dungeon_layouts() {
    use arad_forge::core::script::{buffer::TextBuffer, dungeon, structure, syntax};
    let root = std::path::PathBuf::from(std::env::var_os("ARAD_FORGE_PVF_ROOT").unwrap());
    let mut files = pvf_files(&root);
    if let Some(extra) = std::env::var_os("ARAD_FORGE_EXTRA_PVFS") {
        files.extend(std::env::split_paths(&extra));
    }
    let mut failures = Vec::new();
    let mut total = [0usize; 7];
    for (case, file) in files.iter().enumerate() {
        let source = Source::open(file, EncodingChoice::Auto).unwrap();
        let mut counts = [0usize; 7];
        for path in source
            .paths()
            .into_iter()
            .filter(|p| p.ends_with(".map") || p.ends_with(".dgn"))
        {
            counts[0] += 1;
            let mut previous = Vec::new();
            for mode in [DecompileMode::Structured, DecompileMode::Compatible] {
                let text = match source.render(&path, mode, false) {
                    Rendered::Text { text, lossless, .. } => {
                        if mode == DecompileMode::Structured && text.contains("[greed]") && lossless
                        {
                            let raw = source.read_file(&path);
                            let encoded = encode_text_file(&path, &text, source.text_codec(), &raw);
                            if encoded.as_deref().ok() != Some(raw.as_slice()) {
                                failures.push(format!("roundtrip {case} {path}"));
                            }
                            counts[6] += 1;
                        }
                        text
                    }
                    Rendered::Script { text, .. } => text,
                    _ => {
                        if mode == DecompileMode::Structured {
                            counts[1] += 1;
                        } else if !previous.is_empty() {
                            failures.push(format!("lost script {case} {path}"));
                        }
                        continue;
                    }
                };
                if !text
                    .as_bytes()
                    .windows(7)
                    .any(|b| b.eq_ignore_ascii_case(b"[greed]"))
                {
                    if !previous.is_empty() {
                        failures.push(format!("lost layout {case} {path}"));
                    }
                    continue;
                }
                let buf = TextBuffer::from_text(&text);
                let lines = buf.lines();
                let doc = structure::analyze(lines, &syntax::line_string_states(lines));
                let layouts = dungeon::layouts(lines, &doc.sections);
                let expected = lines
                    .iter()
                    .filter(|s| {
                        s.trim_start()
                            .get(..7)
                            .is_some_and(|tag| tag.eq_ignore_ascii_case("[greed]"))
                    })
                    .count();
                if layouts.len() != expected {
                    failures.push(format!(
                        "{case} {path} {mode:?} {} of {expected}",
                        layouts.len()
                    ));
                }
                let mut signature = Vec::new();
                for layout in layouts {
                    assert!(layout.first_line <= layout.greed_line);
                    match layout.grid {
                        Ok(grid) => {
                            assert_eq!(grid.width * grid.height, grid.rooms.len());
                            assert!(grid.kind != dungeon::Kind::Entrances || grid.width == 2);
                            let mut codes = Vec::new();
                            for room in grid.rooms {
                                let p = room.pos;
                                assert_eq!(&lines[p.line][p.col..room.end().col], room.code());
                                codes.push((
                                    room.code(),
                                    room.start,
                                    room.boss,
                                    room.maps,
                                    room.boss_maps,
                                ));
                            }
                            signature.push(Some((grid.kind, grid.width, grid.height, codes)));
                            if mode == DecompileMode::Structured {
                                counts[match grid.kind {
                                    dungeon::Kind::Dungeon => 2,
                                    dungeon::Kind::Entrances => 3,
                                    dungeon::Kind::Unplaced => 4,
                                }] += 1;
                            }
                        }
                        Err(why) => {
                            signature.push(None);
                            if mode == DecompileMode::Structured {
                                counts[5] += 1;
                                println!(
                                    "  diagnostic {case:02} {path}:{} {why}",
                                    layout.greed_line + 1
                                );
                            }
                        }
                    }
                }
                if mode == DecompileMode::Compatible && previous != signature {
                    failures.push(format!("mode mismatch {case} {path}"));
                }
                previous = signature;
            }
        }
        println!("dungeons {case:02} {counts:?}");
        for (sum, value) in total.iter_mut().zip(counts) {
            *sum += value;
        }
    }
    println!(
        "{} archives: [scripts, non-text, layouts, pair lists, unplaced, diagnostics, lossless plain] {total:?}",
        files.len()
    );
    assert!(total[2] + total[3] > 0);
    assert!(
        failures.is_empty(),
        "{} failures: {:?}",
        failures.len(),
        &failures[..failures.len().min(25)]
    );
}

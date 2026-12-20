// SPDX-License-Identifier: GPL-3.0-only
//! Transaction tests use tiny, synthetic archives, not a GUI or installed game data.

use std::io::Write;

use flate2::{Compression, write::ZlibEncoder};
use tempfile::NamedTempFile;

use super::*;
use crate::core::archive::{lcg, protected::crypto::aes128_ecb};
use crate::core::text::{EncodingChoice, TextEncoding};

fn session(bytes: &[u8]) -> (NamedTempFile, WorkspaceSession) {
    let mut file = NamedTempFile::new().unwrap();
    file.write_all(bytes).unwrap();
    let source = Source::open(file.path(), EncodingChoice::Fixed(TextEncoding::UTF8)).unwrap();
    let mut session = WorkspaceSession::new_ephemeral();
    session.source = Some(Arc::new(RwLock::new(source)));
    (file, session)
}

fn edit(path: &str, content: &str) -> BatchFileEdit {
    BatchFileEdit {
        op: FileOpKind::Edit,
        path: path.into(),
        content: Some(content.into()),
        edits: vec![],
    }
}

// A single group includes a non-script with script-like bytes, an invalid
// UTF-16 entry and a valid one with a BOM and two trailing NULs.
fn nkpi() -> Vec<u8> {
    fn compress(raw: &[u8]) -> Vec<u8> {
        let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(raw).unwrap();
        encoder.finish().unwrap()
    }
    let files: &[(&str, u32, &[u8])] = &[
        ("skill.skl", 1, &[1, 7, 0, 0, 0]),
        ("empty.skl", 1, &[]),
        ("note.txt", 3, &[255, 254, b'a', 0, 0, 0, 0, 0]),
        ("other.bin", 0, &[1, 7, 0, 0, 0]),
        ("bad.txt", 3, &[0, 0xd8]),
    ];
    let mut pool = vec![0];
    let mut rows = Vec::new();
    let mut group = Vec::new();
    for &(name, kind, bytes) in files {
        for field in [
            pool.len() as u32 * 2,
            0,
            0,
            group.len() as u32,
            bytes.len() as u32,
            kind,
        ] {
            rows.extend(field.to_le_bytes());
        }
        pool.extend(name.as_bytes());
        pool.push(0);
        group.extend_from_slice(bytes);
    }
    let pool = lcg::transform(&compress(&pool), lcg::MAGIC_ALT, lcg::seed_from_key("sTrA"));
    let body = lcg::transform(
        &compress(&group),
        lcg::MAGIC_MAIN,
        lcg::seed_from_key("BodY"),
    );
    let mut header = [0; 48];
    header[..4].copy_from_slice(b"nkpi");
    for (offset, size) in [
        (24, files.len()),
        (32, body.len()),
        (36, 1),
        (44, pool.len() + 16),
    ] {
        header[offset..offset + 4].copy_from_slice(&(size as u32).to_le_bytes());
    }
    let mut file = lcg::transform(&header, lcg::MAGIC_MAIN, lcg::seed_from_key("HeaD"));
    file.extend(rows);
    let mask = 0xaa74_472e;
    for word in [0x9a82_f037, mask, mask ^ pool.len() as u32, 0] {
        file.extend(word.to_le_bytes());
    }
    file.extend(pool);
    let sizes = [
        (body.len() as u32).to_le_bytes(),
        (group.len() as u32).to_le_bytes(),
    ]
    .concat();
    file.extend(lcg::transform(
        &sizes,
        lcg::MAGIC_MAIN,
        lcg::seed_from_key("GRPI"),
    ));
    file.extend(body);
    file
}

#[test]
fn nkpi_flags_require_a_reversible_rendering_and_an_editable_archive() {
    use DecompileMode::*;
    let mut bytes = nkpi();
    for editable in [true, false] {
        let (_file, s) = session(&bytes);
        for mode in [Structured, Compatible, NkpiTokens] {
            let read = |path| s.render_entry_for_mcp(path, mode, false).unwrap();
            let script = read("skill.skl");
            assert!(matches!(script.rendered, Rendered::Script { .. }));
            assert_eq!(script.is_script_editable, editable && mode == NkpiTokens);
            assert_eq!(
                read("empty.skl").is_script_editable,
                editable && mode == NkpiTokens
            );
            assert!(!read("other.bin").is_script_editable);
            assert_eq!(read("note.txt").is_text_editable, editable);
            assert!(!read("bad.txt").is_text_editable);
        }
        // An inconsistent body size makes the archive read-only.
        bytes.push(0);
    }
}

#[test]
fn nkpi_patches_raw_tokens_and_rolls_back_exact_prior_bytes() {
    let (_file, mut s) = session(&nkpi());
    let source = s.source_clone().unwrap();
    let read = |path: &str| source.read().unwrap().read_file(path);
    assert!(s.select_file("skill.skl").unwrap().read_only);
    let original = read("skill.skl");
    s.apply_ai_batch_edits(&[edit("note.txt", "prior")], false, "first")
        .unwrap();
    let prior = read("note.txt");
    let previous_id = s.history.last_transaction_id().unwrap();
    let patch = BatchFileEdit {
        op: FileOpKind::Edit,
        path: "/SKILL.skl".into(),
        content: None,
        edits: vec![TextPatch {
            old_text: "1\t7".into(),
            new_text: "3\t2\n1\t42".into(),
            replace_all: false,
        }],
    };
    let batch = [patch, edit("note.txt", "水")];
    let preview = s.dry_run_ai_batch_edits(&batch, true).unwrap();
    assert!(preview.iter().all(|file| file.passed));
    assert_eq!(read("skill.skl"), original);
    assert_eq!(read("note.txt"), prior);
    let (applied, doc) = s.apply_ai_batch_edits(&batch, true, "  second  ").unwrap();
    assert!(doc.unwrap().read_only);
    assert_eq!(s.selected_raw, [3, 2, 0, 0, 0, 1, 42, 0, 0, 0]);
    assert_eq!(read("note.txt"), [255, 254, 0x34, 0x6c, 0, 0, 0, 0]);
    assert_eq!(applied[0].kind, HistoryKind::ScriptEdit);
    assert_eq!(applied[1].kind, HistoryKind::TextEdit);
    for (result, check) in applied.iter().zip(preview) {
        assert_eq!(result.byte_len, check.byte_len);
        let step = &s.history.steps[result.step_no - 1];
        assert_eq!(step.actor, HistoryActor::Ai);
        assert_eq!(step.note.as_deref(), Some("second"));
    }
    assert_ne!(s.history.last_transaction_id().unwrap(), previous_id);
    let target = s.history.last_transaction_target().unwrap();
    assert_eq!(target, 1);
    s.checkout_history(target).unwrap();
    assert_eq!(s.selected_raw, original);
    assert_eq!(read("note.txt"), prior);
    s.checkout_history(3).unwrap();
    assert_eq!(s.selected_raw.len(), 10);
    assert_eq!(s.rollback_last_ai_batch().unwrap().1, 3);
    assert_eq!(read("note.txt"), [255, 254, b'a', 0, 0, 0, 0, 0]);
}

#[test]
fn invalid_unchanged_and_stale_edits_cannot_partially_commit() {
    let (_file, mut s) = session(&nkpi());
    s.select_file("note.txt").unwrap();
    let original = s.selected_raw.clone();
    let revision = s.history.revision();
    let source = s.source_clone().unwrap();
    for (text, line) in [
        ("#PVF_File\n42", 1),
        ("#NKPI_Tokens none\n1 5\n3 -1", 3),
        ("#NKPI_Tokens none\n1 7 // same bytes", 1),
    ] {
        let batch = [edit("note.txt", "partial"), edit("skill.skl", text)];
        let preview = s.dry_run_ai_batch_edits(&batch, false).unwrap();
        assert!(preview[0].passed);
        assert_eq!(preview[1].diagnostics[0].0, line);
        assert!(s.apply_ai_batch_edits(&batch, false, "invalid").is_err());
    }
    let batch = [
        edit("note.txt", "partial"),
        edit("skill.skl", "#NKPI_Tokens B0D0\n1 8"),
    ];
    let prepared = s.prepare_ai_batch_edits(&batch, false).unwrap();
    source
        .write()
        .unwrap()
        .replace_entry("skill.skl", &[1, 9, 0, 0, 0])
        .unwrap();
    assert!(s.commit_ai_batch_edits(prepared, "stale").is_err());
    let archive = source.read().unwrap();
    assert_eq!(archive.read_file("skill.skl"), [1, 9, 0, 0, 0]);
    assert_eq!(archive.read_file("note.txt"), original);
    assert_eq!(s.selected_raw, original);
    assert_eq!(s.history.revision(), revision);
}

#[test]
fn identical_bytes_do_not_authorize_a_different_archive_or_history_branch() {
    let fixture = nkpi();
    let (_first, mut s) = session(&fixture);
    let (_second, mut other) = session(&fixture);
    let edits = [edit("empty.skl", "#NKPI_Tokens B0D0\n1 9")];
    let prepared = s.prepare_ai_batch_edits(&edits, false).unwrap();
    assert!(
        other
            .commit_ai_batch_edits(prepared, "different archive")
            .is_err()
    );
    assert!(other.history.is_empty());

    let prepared = s.prepare_ai_batch_edits(&edits, false).unwrap();
    s.apply_ai_batch_edits(&edits, false, "intervening edit")
        .unwrap();
    s.checkout_history(0).unwrap();
    assert!(s.commit_ai_batch_edits(prepared, "stale").is_err());
    assert!(s.history.can_redo());
    s.checkout_history(1).unwrap();
    let entry = s
        .render_entry_for_mcp("empty.skl", DecompileMode::NkpiTokens, false)
        .unwrap();
    assert_eq!(entry.raw, [0xb0, 0xd0, 1, 9, 0, 0, 0]);
}

#[test]
fn legacy_channel_validates_before_writing_and_undo_restores_the_original() {
    let key = *b"20060101000000\0\0";
    let mut header = [0u8; 32];
    header[..16].copy_from_slice(&key);
    let mut bytes = Vec::new();
    for word in header.as_chunks::<4>().0 {
        bytes.extend((u32::from_le_bytes(*word).rotate_right(19) ^ 0x02a8_86ae).to_le_bytes());
    }
    bytes.extend([0; 16]);
    let original = "[dungeon]\n[server]\n[/server]\n";
    let mut body = original.as_bytes().to_vec();
    body.resize(32, 0);
    aes128_ecb(body.as_chunks_mut().0, &key, true);
    bytes.extend(32u32.to_le_bytes());
    bytes.extend(body);
    let (_file, mut s) = session(&bytes);
    let path = "channel.txt";
    assert!(!s.select_file(path).unwrap().read_only);
    for text in [original, "[dungeon]", "[dungeon]\n[server]\n[/server]\n\0"] {
        let bad = [edit(path, text)];
        assert!(!s.dry_run_ai_batch_edits(&bad, false).unwrap()[0].passed);
        assert!(s.apply_ai_batch_edits(&bad, false, "invalid").is_err());
    }
    for op in [
        FileOpKind::Delete,
        FileOpKind::Create { clone_from: None },
        FileOpKind::Create {
            clone_from: Some(path.into()),
        },
    ] {
        let item = BatchFileEdit {
            op,
            ..edit(path, original)
        };
        assert!(
            s.dry_run_ai_batch_edits(&[item], false)
                .unwrap_err()
                .contains("不支持新建")
        );
    }
    assert!(s.history.is_empty());
    let changed = "[dungeon]\n[server]\n1\n[/server]\n";
    s.apply_ai_batch_edits(&[edit(path, changed)], false, "edit")
        .unwrap();
    assert_eq!(s.selected_raw, changed.as_bytes());
    s.rollback_last_ai_batch().unwrap();
    assert_eq!(s.selected_raw, original.as_bytes());
}

#[test]
fn classic_string_deltas_survive_publication_redo_and_same_size_invalidation() {
    use crate::core::archive::classic::{ClassicPack, tables::StringTable};
    let mut table = StringTable::new(TextEncoding::UTF8);
    let body = compile(&mut table, "#PVF_File\n[name]\n\t`base`\n").unwrap();
    let pack = ClassicPack::from_memory_files(
        b"test".to_vec(),
        1,
        0,
        TextEncoding::UTF8,
        &[
            ("stringtable.bin", &table.create_string_table()),
            ("first.skl", &body),
            ("second.skl", &body),
        ],
    );
    let mut s = WorkspaceSession::new_ephemeral();
    s.host = super::super::WorkspaceHost::Cli;
    s.source = Some(Arc::new(RwLock::new(Source::Classic(pack))));
    let source = s.source_clone().unwrap();
    let snapshot = || {
        let guard = source.read().unwrap();
        let Source::Classic(pack) = &*guard else {
            unreachable!()
        };
        (
            pack.strtable.create_string_table(),
            pack.strtable.updated,
            guard.read_file("stringtable.bin"),
        )
    };
    let baseline = snapshot();
    let batch = [
        edit("first.skl", "#PVF_File\n[name]\n\t`one`"),
        edit("second.skl", "#PVF_File\n[name]\n\t`one`\t`two`"),
    ];
    let preview = s.prepare_ai_batch_edits(&batch, false).unwrap();
    assert_eq!(snapshot(), baseline);
    s.commit_ai_batch_edits(preview, "batch").unwrap();
    let edited = snapshot();
    assert_ne!(edited.0, baseline.0);
    let dir = tempfile::tempdir().unwrap();
    let output = dir.path().join("copy.pvf");
    s.save_verified_copy(&output).unwrap();
    assert_eq!(snapshot(), edited);
    assert_eq!(
        Source::open(&output, EncodingChoice::Auto)
            .unwrap()
            .read_file("stringtable.bin"),
        edited.0
    );
    s.checkout_history(1).unwrap();
    assert_ne!(snapshot().0, edited.0);
    assert!(
        s.save_verified_copy(&dir.path().join("partial.pvf"))
            .is_err()
    );
    s.checkout_history(0).unwrap();
    assert_eq!(snapshot(), baseline);
    s.checkout_history(2).unwrap();
    assert_eq!(snapshot(), edited);
    s.checkout_history(0).unwrap();
    let stale = s.prepare_ai_batch_edits(&batch, false).unwrap();
    if let Source::Classic(pack) = &mut *source.write().unwrap() {
        let mut replacement = StringTable::new(TextEncoding::UTF8);
        replacement.add("[name]");
        replacement.add("other");
        replacement.updated = false;
        assert_eq!(replacement.len(), pack.strtable.len());
        pack.strtable = replacement;
    }
    assert!(s.commit_ai_batch_edits(stale, "stale").is_err());
    assert!(s.checkout_history(2).is_err());
    assert_eq!(s.history.cursor, 0);
    assert_eq!(source.read().unwrap().read_file("first.skl"), body);
}

#[test]
fn oversized_replace_all_is_rejected_before_building_the_result() {
    let patch = TextPatch {
        old_text: "x".into(),
        new_text: "a".repeat(8192),
        replace_all: true,
    };
    assert!(apply_patches(&"x".repeat(4096), &[patch]).is_err());
}

#[test]
fn nkpi_wide_pool_delta_rolls_back_reapplies_and_previews_with_redo() {
    let (_file, mut s) = session(&nkpi());
    let source = s.source_clone().unwrap();
    let base_len = {
        let g = source.read().unwrap();
        let Source::Nkpi(pack) = &*g else {
            unreachable!()
        };
        pack.pool_w().len()
    };
    let batch = [edit("skill.skl", "#NKPI_Tokens none\n6\t\"全新词条\"")];
    s.apply_ai_batch_edits(&batch, false, "intern wide")
        .unwrap();
    let after_len = {
        let g = source.read().unwrap();
        let Source::Nkpi(pack) = &*g else {
            unreachable!()
        };
        pack.pool_w().len()
    };
    assert!(after_len > base_len);
    assert!(s.history.string_delta_crc32(0).is_some());

    // Undo rolls back wide pool to exact baseline length
    s.checkout_history(0).unwrap();
    {
        let mut g = source.write().unwrap();
        let Source::Nkpi(pack) = &*g else {
            unreachable!()
        };
        assert_eq!(pack.pool_w().len(), base_len);
        // preview_with_redo temporarily makes the undone wide string visible
        let preview_len = s
            .history
            .preview_with_redo(&mut g, |src| match src {
                Source::Nkpi(p) => p.pool_w().len(),
                _ => 0,
            })
            .unwrap();
        assert_eq!(preview_len, after_len);
        let Source::Nkpi(pack) = &*g else {
            unreachable!()
        };
        assert_eq!(pack.pool_w().len(), base_len);
    }

    // Redo restores the exact wide pool bytes
    s.checkout_history(1).unwrap();
    let redo_len = {
        let g = source.read().unwrap();
        let Source::Nkpi(pack) = &*g else {
            unreachable!()
        };
        pack.pool_w().len()
    };
    assert_eq!(redo_len, after_len);
}

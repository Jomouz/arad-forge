// SPDX-License-Identifier: GPL-3.0-only
//! Integration tests for `core::script` (buffer, edit_ops, syntax, structure, formatting, paths),
//! `core::text::search`, and `CodeEditor` editing ergonomics.

use arad_forge::core::script::buffer::TextBuffer;
use arad_forge::core::script::paths::{
    extract_adjacent_frame_index, is_media_ref_path, looks_like_path,
    preceding_img_on_line_or_prev, quoted_media_at_col, resolve_ref,
};
use arad_forge::core::script::structure::{analyze, format_document, tokens_equal_ignoring_ws};
use arad_forge::core::script::syntax::{TokenKind, line_string_states, tokenize_line};
use arad_forge::core::text::search::{SearchOptions, find_all, find_matches, replace_all};

#[test]
fn buffer_syntax_structure_format_and_paths_work_end_to_end() {
    let raw =
        "#PVF_File\r\n   [MOTION]\r\n[BASE ANI]\r\n`../animation/proc.ani`\r\n  [/MOTION]\r\n";
    let buf = TextBuffer::from_text(raw);
    assert_eq!(buf.to_text(), raw);

    let states = line_string_states(buf.lines());
    let (toks, _) = tokenize_line(buf.line(0), states[0]);
    assert_eq!(toks[0].kind, TokenKind::Header);

    let st = analyze(buf.lines(), &states);
    assert_eq!(st.sections.len(), 2);
    assert_eq!(st.sections[0].end_line, 4);
    assert_eq!(st.breadcrumb(3), vec![0, 1]);

    let fmt = format_document(buf.lines(), &states);
    assert!(tokens_equal_ignoring_ws(buf.lines(), &fmt));
    assert_eq!(fmt[2], "\t[BASE ANI]");
    assert_eq!(fmt[3], "\t\t`../animation/proc.ani`");

    assert!(looks_like_path("../animation/proc.ani"));
    let resolved = resolve_ref(
        "aicharacter/mirror/action/proc.act",
        "../animation/proc.ani",
        |p| p == "aicharacter/mirror/animation/proc.ani",
    );
    assert_eq!(
        resolved.as_deref(),
        Some("aicharacter/mirror/animation/proc.ani")
    );
}

#[test]
fn equipment_paths_fall_back_to_the_equipment_directory() {
    let current = "character/swordman/swordman.chr";
    let reference = "character/swordman/growtype/weaponmaster.equ";
    let relative = "character/swordman/character/swordman/growtype/weaponmaster.equ";
    let equipment = "equipment/character/swordman/growtype/weaponmaster.equ";
    for (existing, expected) in [
        (vec![equipment], Some(equipment)),
        (vec![equipment, reference], Some(reference)),
        (vec![equipment, reference, relative], Some(relative)),
        (vec![], None),
    ] {
        assert_eq!(
            resolve_ref(current, reference, |path| existing.contains(&path)).as_deref(),
            expected
        );
    }
    assert_eq!(
        resolve_ref(
            current,
            "`Character\\Swordman\\Growtype\\WeaponMaster.EQU`",
            |path| path == equipment
        )
        .as_deref(),
        Some(equipment)
    );
    for explicit in [
        "/character/swordman/growtype/weaponmaster.equ",
        "./character/swordman/growtype/weaponmaster.equ",
        "../character/swordman/growtype/weaponmaster.equ",
    ] {
        assert_eq!(
            resolve_ref(current, explicit, |path| path == equipment),
            None
        );
        assert_eq!(
            resolve_ref(current, explicit, |path| path == reference).as_deref(),
            Some(reference)
        );
    }
}

#[test]
fn percent_s_template_and_media_frame_hover_heuristics() {
    let resolved = resolve_ref("equipment/character/mage.lay", "%s/stay.ani", |p| {
        p == "character/mage/animation/stay.ani"
    });
    assert_eq!(
        resolved.as_deref(),
        Some("character/mage/animation/stay.ani")
    );

    assert!(is_media_ref_path("Item/potion.img"));
    assert!(is_media_ref_path("Creature/balam/stay.ani"));
    assert!(!is_media_ref_path(".img"));

    let lines: Vec<String> = [
        "[icon]",
        "\t`Item/stackable/potion.img`",
        "\t12",
        "[IMAGE] 'Creature/Balam/Balam.img' 25",
    ]
    .iter()
    .map(|s| (*s).to_owned())
    .collect();
    assert_eq!(
        extract_adjacent_frame_index(&lines, 1, lines[1].len()),
        Some(12)
    );
    assert_eq!(
        preceding_img_on_line_or_prev(&lines, 2, 1).map(|(p, _)| p),
        Some("Item/stackable/potion.img".to_owned())
    );
    let qcol = lines[3].find("Balam").unwrap();
    let (qpath, qrange) = quoted_media_at_col(&lines[3], qcol).expect("quoted img");
    assert_eq!(qpath, "Creature/Balam/Balam.img");
    assert_eq!(
        extract_adjacent_frame_index(&lines, 3, qrange.end),
        Some(25)
    );

    let incomplete = ["'".into(), " 12".into()];
    assert_eq!(preceding_img_on_line_or_prev(&incomplete, 1, 1), None);
}

#[test]
fn search_and_replace_regex_whole_word_and_cjk() {
    let lines: Vec<String> = ["[skill] 鬼剑士 鬼剑士X", "val=123 val=456 value=789"]
        .iter()
        .map(|s| (*s).to_owned())
        .collect();
    let hits = find_all(&lines, "鬼剑士", SearchOptions::default()).unwrap();
    assert_eq!(hits.len(), 2);

    let ww_cjk = find_all(
        &lines,
        "鬼剑士",
        SearchOptions {
            whole_word: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(ww_cjk.len(), 1);

    let ww_ascii = find_all(
        &lines,
        "val",
        SearchOptions {
            whole_word: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(ww_ascii.len(), 2);

    let (out, cnt) = replace_all(
        &lines,
        r"val=(\d+)",
        "v=$1",
        SearchOptions {
            regex: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(cnt, 2);
    assert_eq!(out[1], "v=123 v=456 value=789");

    let (out, changed) = replace_all(
        &["10 2 30".to_owned()],
        r"(\d)0?",
        "$1",
        SearchOptions {
            regex: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(changed, 2);
    assert_eq!(out, ["1 2 3"]);
}

#[test]
fn find_reports_only_actual_truncation() {
    let mut lines = vec!["x".repeat(50_000)];
    let exact = find_matches(&lines, "x", SearchOptions::default()).unwrap();
    assert_eq!(exact.ranges.len(), 50_000);
    assert!(!exact.truncated);
    lines[0].push('x');
    let capped = find_matches(&lines, "x", SearchOptions::default()).unwrap();
    assert_eq!(capped.ranges, exact.ranges);
    assert!(capped.truncated);
}

#[cfg(feature = "gui")]
#[test]
fn code_editor_commands_smart_pairs_zoom_and_active_tag() {
    use arad_forge::core::script::buffer::Pos;
    use arad_forge::ui::widgets::CodeEditor;

    let mut ed = CodeEditor::new();
    ed.set_text("[HP MAX]\n100\n200".into(), false);
    ed.goto_line(1);

    assert_eq!(ed.active_tag_norm().as_deref(), Some("hp max"));

    ed.toggle_comment(100);
    assert_eq!(ed.text(), "[HP MAX]\n// 100\n200");
    ed.toggle_comment(200);
    assert_eq!(ed.text(), "[HP MAX]\n100\n200");

    ed.duplicate_line(300);
    assert_eq!(ed.text(), "[HP MAX]\n100\n100\n200");
    assert!(ed.undo());
    assert_eq!(ed.text(), "[HP MAX]\n100\n200");

    ed.move_lines(false, 400);
    assert_eq!(ed.text(), "[HP MAX]\n200\n100");
    assert!(ed.undo());
    assert_eq!(ed.text(), "[HP MAX]\n100\n200");

    ed.set_text(String::new(), false);
    ed.insert_typed_smart("[", false, 500);
    assert_eq!(ed.text(), "[]");
    assert_eq!(ed.caret(), Pos::new(0, 1));
    ed.backspace_smart(600);
    assert_eq!(ed.text(), "");

    ed.insert_typed_smart("`", false, 700);
    assert_eq!(ed.text(), "``");
    ed.insert_typed_smart("abc", false, 800);
    ed.insert_typed_smart("`", false, 900);
    assert_eq!(ed.text(), "`abc`");
    assert_eq!(ed.caret(), Pos::new(0, 5));

    let base = ed.font_size();
    ed.adjust_font_size(2.0);
    assert!((ed.font_size() - (base + 2.0)).abs() < 0.01);
    ed.reset_font_size();
    assert!((ed.font_size() - base).abs() < 0.01);
}
#[test]
fn text_buffer_preserves_mixed_line_endings_through_undo_and_redo() {
    use arad_forge::core::script::buffer::{Edit, EditKind, Pos, Selection, TextBuffer, UndoStack};
    let original = "甲\r\n乙\n丙\r丁";
    let mut buf = TextBuffer::from_text(original);
    assert_eq!(buf.to_text(), original);
    let start = Pos::new(0, 3);
    let removed = buf.delete(start, Pos::new(2, 0));
    assert_eq!(removed, "\r\n乙\n");
    let inserted = "\r戊\r\n".to_owned();
    let end = buf.insert(start, &inserted);
    let changed = buf.to_text();
    assert_eq!(changed, "甲\r戊\r\n丙\r丁");
    let mut undo = UndoStack::default();
    undo.push(Edit {
        start,
        removed,
        inserted,
        before: Selection::collapsed(start),
        after: Selection::collapsed(end),
        kind: EditKind::Other,
        at_ms: 0,
    });
    undo.undo(&mut buf).unwrap();
    assert_eq!(buf.to_text(), original);
    undo.redo(&mut buf).unwrap();
    assert_eq!(buf.to_text(), changed);
}

#[test]
fn line_editing_commands_keep_existing_line_endings() {
    use arad_forge::core::script::buffer::{Pos, Selection, TextBuffer};
    use arad_forge::core::script::edit_ops::{
        duplicate_lines_op, indent_lines_op, move_lines_op, toggle_comment_op,
    };

    let original = TextBuffer::from_text("a\r\nb\nc\rd");
    let range = Selection::new(Pos::new(1, 0), Pos::new(2, 1));
    for (op, expected) in [
        (toggle_comment_op(&original, range), "a\r\n// b\n// c\rd"),
        (indent_lines_op(&original, range, false), "a\r\n\tb\n\tc\rd"),
        (duplicate_lines_op(&original, range), "a\r\nb\nc\rb\nc\rd"),
        (
            move_lines_op(&original, range, true).unwrap(),
            "b\r\nc\na\rd",
        ),
        (
            move_lines_op(&original, range, false).unwrap(),
            "a\r\nd\nb\rc",
        ),
    ] {
        let mut buf = original.clone();
        buf.delete(op.start, op.end);
        buf.insert(op.start, &op.text);
        assert_eq!(buf.to_text(), expected);
    }
}

#[test]
fn typed_cr_starts_a_separate_undo_step() {
    use arad_forge::core::script::buffer::{Edit, EditKind, Pos, Selection, TextBuffer, UndoStack};

    let mut buf = TextBuffer::default();
    let mut undo = UndoStack::default();
    let mut start = Pos::new(0, 0);
    for text in ["a", "\r"] {
        let end = buf.insert(start, text);
        undo.push(Edit {
            start,
            removed: String::new(),
            inserted: text.to_owned(),
            before: Selection::collapsed(start),
            after: Selection::collapsed(end),
            kind: EditKind::Typing,
            at_ms: 0,
        });
        start = end;
    }
    assert_eq!(buf.to_text(), "a\r");
    undo.undo(&mut buf).unwrap();
    assert_eq!(buf.to_text(), "a");
    undo.redo(&mut buf).unwrap();
    assert_eq!(buf.to_text(), "a\r");
}

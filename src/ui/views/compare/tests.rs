// SPDX-License-Identifier: GPL-3.0-only
use super::*;
use crate::core::{
    archive::{DecompileMode, classic::pack::ClassicPack, crypto::CLASSIC_XOR_KEY},
    text::{EncodingChoice, TextEncoding},
};
use worker::Progress;

const FORMAT: Format = Format {
    encoding: EncodingChoice::Auto,
    mode: DecompileMode::Structured,
    links: false,
};
fn pack(files: &[(&str, &[u8])]) -> Source {
    Source::Classic(ClassicPack::from_memory_files(
        b"compare-fixture".to_vec(),
        1,
        CLASSIC_XOR_KEY,
        TextEncoding::UTF8,
        files,
    ))
}

#[test]
fn compare_names_bytes_and_filters_are_directional() {
    let base = pack(&[
        ("DIR\\same.txt", b"same"),
        ("DIR/EDIT.txt", b"abc"),
        ("gone.txt", b""),
        ("longer.txt", b"x"),
        ("same.bin", b"\0\x01"),
    ]);
    let current = RwLock::new(pack(&[
        ("dir/same.txt", b"same"),
        ("dir/edit.txt", b"xyz"),
        ("new.txt", b""),
        ("longer.txt", b"xx"),
        ("same.bin", b"\0\x01"),
    ]));
    let report = archive::scan(&base, &current, &Progress::default()).unwrap();
    assert_eq!(report.counts, [1, 1, 2, 0]);
    assert_eq!(
        (0..report.len()).map(|i| report.row(i)).collect::<Vec<_>>(),
        [
            ("dir/edit.txt", Kind::Changed),
            ("gone.txt", Kind::Deleted),
            ("longer.txt", Kind::Changed),
            ("new.txt", Kind::Added)
        ]
    );
    let mut f = Filter {
        input: " DIR\\Edi ".into(),
        ..Default::default()
    };
    f.update(&report, 0);
    assert_eq!(f.hits, [0]);
    f.update(&report, 1);
    assert!(f.hits.is_empty());
    f.input.clear();
    f.update(&report, 1);
    assert_eq!(f.hits, [3]);
    assert_eq!(base.read_file("dir/edit.txt"), b"abc");
    assert_eq!(current.read().unwrap().read_file("dir/edit.txt"), b"xyz");
}

#[test]
fn duplicate_paths_charge_the_budget_once_in_each_direction() {
    let gone = "a".repeat(4097);
    let added = "b".repeat(4097);
    let base = pack(&[(&gone, b""), (&gone, b""), ("same", b"x"), ("SAME", b"y")]);
    let current = RwLock::new(pack(&[(&added, b""), (&added, b""), ("same", b"y")]));
    let p = Progress::default();
    let report = archive::scan(&base, &current, &p).unwrap();
    assert_eq!(report.omitted, 2);
    assert_eq!(report.len(), 0);
    assert_eq!(p.done.load(Ordering::Relaxed), 7);
}

#[test]
fn save_materializing_a_pending_table_expires_the_scan() {
    let files: &[(&str, &[u8])] = &[("stringtable.bin", &[0, 0, 0, 0, 4, 0, 0, 0])];
    let base = pack(files);
    let mut source = pack(files);
    let Source::Classic(pack) = &mut source else {
        unreachable!()
    };
    pack.strtable.add("new");
    let current = RwLock::new(source);
    let p = Progress::default();
    let report = archive::scan(&base, &current, &p).unwrap();
    assert_eq!(report.row(0), ("stringtable.bin", Kind::Unverified));
    assert!(!report.table_finalized(&current));
    let dir = tempfile::tempdir().unwrap();
    current
        .write()
        .unwrap()
        .save(
            &dir.path().join("copy.pvf"),
            &std::sync::atomic::AtomicU32::new(0),
        )
        .unwrap();
    assert!(report.table_finalized(&current));
    let fresh = archive::scan(&base, &current, &p).unwrap();
    assert_eq!(fresh.row(0), ("stringtable.bin", Kind::Changed));
    assert!(!fresh.table_finalized(&current));
}

#[test]
fn draft_budget_counts_actual_line_endings() {
    let exact = format!("{}\n", " ".repeat(4095)).repeat(256);
    assert_eq!(exact.len(), lines::MAX_TEXT);
    let mut editor = CodeEditor::new();
    editor.set_text(exact.clone(), false);
    assert_eq!(bounded_draft(&editor).as_ref(), Some(&exact));
    editor.set_text(exact.replacen('\n', "\r\n", 1), false);
    assert!(bounded_draft(&editor).is_none());
}

#[test]
fn hunks_and_line_numbers_preserve_final_newline_edits() {
    let diff = lines::compare(
        "a\r\nb\r\nc\r\nd".into(),
        "a\nx\nc\nd\n".into(),
        &Progress::default(),
    )
    .unwrap();
    assert_eq!(diff.hunks, [1, 4]);
    assert_eq!((diff.added, diff.removed), (2, 2));
    assert_eq!(
        diff.lines
            .iter()
            .map(|l| (l.old, l.new, l.text.as_str()))
            .collect::<Vec<_>>(),
        [
            (Some(1), Some(1), "a\n"),
            (Some(2), None, "b\n"),
            (None, Some(2), "x\n"),
            (Some(3), Some(3), "c\n"),
            (Some(4), None, "d"),
            (None, Some(4), "d\n")
        ]
    );
}

#[test]
fn repeated_lines_have_minimal_edits_and_roundtrip_both_sides() {
    let examples: Vec<String> = (1u32..64)
        .map(|n| {
            (0..n.ilog2())
                .map(|i| if n & (1 << i) == 0 { "a\n" } else { "b\n" })
                .collect()
        })
        .collect();
    for a in &examples {
        for b in &examples {
            let d = lines::compare(a.clone(), b.clone(), &Progress::default()).unwrap();
            let left: String = d
                .lines
                .iter()
                .filter(|l| l.old.is_some())
                .map(|l| l.text.as_str())
                .collect();
            let right: String = d
                .lines
                .iter()
                .filter(|l| l.new.is_some())
                .map(|l| l.text.as_str())
                .collect();
            assert_eq!((&left, &right), (a, b));
            // Small independent LCS oracle, including duplicate-line tie cases.
            let mut lcs = [[0usize; 6]; 6];
            for (i, x) in a.lines().enumerate() {
                for (j, y) in b.lines().enumerate() {
                    lcs[i + 1][j + 1] = if x == y {
                        lcs[i][j] + 1
                    } else {
                        lcs[i + 1][j].max(lcs[i][j + 1])
                    };
                }
            }
            let (n, m) = (a.lines().count(), b.lines().count());
            assert_eq!(d.added + d.removed, n + m - 2 * lcs[n][m]);
        }
    }
}

#[test]
fn bounded_preview_keeps_binary_and_incomplete_entries_out_of_text() {
    let p = Progress::default();
    let base = pack(&[("binary.txt", b"abc\0def"), ("truncated.txt", b"abcd")]);
    assert!(archive::base_text(&base, "binary.txt", FORMAT, &p).is_err());
    let mut current = pack(&[("binary.txt", b"abc\0def"), ("truncated.txt", b"abcd")]);
    let Source::Classic(pack) = &mut current else {
        unreachable!()
    };
    pack.get_file_mut("truncated.txt").unwrap().override_data = None;
    let current = RwLock::new(current);
    assert_eq!(
        archive::scan(&base, &current, &p).unwrap().row(0),
        ("truncated.txt", Kind::Unverified)
    );
    assert!(archive::current_text(&current, "truncated.txt", FORMAT, &p).is_err());
    for too_long in [
        "x".repeat(4097),
        "\n".repeat(lines::MAX_LINES + 1),
        "a".repeat(lines::MAX_TEXT + 1),
    ] {
        assert!(lines::compare(String::new(), too_long, &p).is_err());
    }
    let d = lines::compare(
        format!("first\n{}last\n", "a\n".repeat(600)),
        format!("first\n{}last\n", "b\n".repeat(600)),
        &p,
    )
    .unwrap();
    assert!(d.coarse);
    assert_eq!((d.added, d.removed, d.hunks), (600, 600, vec![1]));
}

#[test]
fn classic_preview_rejects_unbudgeted_link_targets_before_rendering() {
    let source = pack(&[
        ("broken.equ", &[0xb0, 0xd0, 9, 0, 0, 0, 0, 2, 0, 0, 0, 0]),
        ("short.equ", &[0xb0, 0xd0, 9, 0, 0, 0, 0, 10]),
        ("valid.equ", &[0xb0, 0xd0, 9, 0, 0, 0, 0, 10, 0, 0, 0, 0]),
    ]);
    let p = Progress::default();
    for path in ["broken.equ", "short.equ"] {
        assert!(archive::base_text(&source, path, FORMAT, &p).is_err());
    }
    assert!(
        archive::base_text(&source, "valid.equ", FORMAT, &p)
            .unwrap()
            .is_some()
    );
}

#[test]
fn nkpi_preview_bounds_the_group_and_checks_the_renderers_token_alignment() {
    use crate::core::archive::lcg;

    // A five-byte script in a group declaring 16 MiB + 1. No string pools:
    // the only directory key is empty. The dummy body must not be inflated.
    let mut header = [0u8; 48];
    header[..4].copy_from_slice(b"nkpi");
    header[24] = 1;
    header[32] = 1;
    header[36] = 1;
    lcg::decrypt("HeaD", &mut header);
    let mut row = [0u8; 24];
    row[16] = 5;
    row[20] = 1;
    let mut group = [1, 0, 0, 0, 1, 0, 0, 1];
    lcg::decrypt("GRPI", &mut group);
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("group.pvf");
    std::fs::write(&file, [header.as_slice(), &row, &group, &[0]].concat()).unwrap();
    let mut source = Source::open(&file, FORMAT.encoding).unwrap();
    let p = Progress::default();
    let preview = |source: &Source| archive::base_text(source, "", FORMAT, &p);
    assert!(preview(&source).unwrap_err().contains("16 MiB"));

    // In-memory edits do not need the group. An aligned stream starting with
    // B0 D0 is headerless: the following 513 sections must still be counted.
    let mut script = vec![0xb0, 0xd0, 0, 0, 0];
    script.extend([3, 0, 0, 0, 0].repeat(513));
    let Source::Nkpi(pack) = &mut source else {
        unreachable!()
    };
    pack.apply_replacement(0, Some(&script));
    assert!(preview(&source).unwrap_err().contains("分节"));
}

#[test]
fn identical_utf8_bom_export_has_no_first_line_edit() {
    let bytes = b"\xef\xbb\xbfhello\r\n";
    let current = RwLock::new(pack(&[("note.txt", bytes)]));
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("note.txt");
    std::fs::write(&file, bytes).unwrap();
    let p = Progress::default();
    let old = archive::external_text(&file, "note.txt", &current, &p).unwrap();
    let new = archive::current_text(&current, "note.txt", FORMAT, &p)
        .unwrap()
        .unwrap();
    assert!(lines::compare(old, new, &p).unwrap().hunks.is_empty());
}

#[test]
fn classic_preview_resolves_each_archives_own_table() {
    let make = |word: &str| {
        let mut source = pack(&[("sample.equ", &[0xb0, 0xd0, 7, 0, 0, 0, 0])]);
        let Source::Classic(pack) = &mut source else {
            unreachable!()
        };
        assert_eq!(pack.strtable.add(word), 0);
        source
    };
    let p = Progress::default();
    let base = make("before");
    let current = RwLock::new(make("after"));
    let old = archive::base_text(&base, "sample.equ", FORMAT, &p)
        .unwrap()
        .unwrap();
    let new = archive::current_text(&current, "sample.equ", FORMAT, &p)
        .unwrap()
        .unwrap();
    assert!(old.contains("before") && new.contains("after"));
    let diff = lines::compare(old, new, &p).unwrap();
    assert_eq!((diff.removed, diff.added), (1, 1));
}

fn wait(worker: &mut Worker) -> Output {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(reply) = worker.poll() {
            return reply.unwrap();
        }
        assert!(Instant::now() < deadline, "worker did not complete");
        std::thread::sleep(Duration::from_millis(2));
    }
}

#[test]
fn cancellation_and_latest_only_draft_do_not_wait_for_session() {
    let current = Arc::new(RwLock::new(pack(&[("a.txt", b"applied")])));
    let held = current.write().unwrap();
    let mut worker = Worker::new().unwrap();
    worker.start(current.clone(), FORMAT, Request::Scan(None));
    worker.cancel(true);
    assert!(worker.progress().is_none());
    for i in 0..100 {
        worker.start(
            current.clone(),
            FORMAT,
            Request::File {
                path: "a.txt".into(),
                reference: Reference::Entry("a.txt".into()),
                draft: Some(format!("draft{i}")),
            },
        );
    }
    assert!(Arc::strong_count(&current) <= 3);
    drop(held);
    let Output::Lines(diff) = wait(&mut worker) else {
        panic!("expected lines")
    };
    assert_eq!(diff.lines[0].text, "applied");
    assert_eq!(diff.lines[1].text, "draft99");
    assert_eq!(current.read().unwrap().read_file("a.txt"), b"applied");
}

fn write_pack(path: &std::path::Path, files: &[(&str, &[u8])]) {
    pack(files)
        .save(path, &std::sync::atomic::AtomicU32::new(0))
        .unwrap();
}

#[test]
fn disk_original_includes_applied_changes_but_writes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("original.pvf");
    write_pack(&file, &[("s.txt", b"a\nb\n"), ("old.txt", b"gone\n")]);
    let original = std::fs::read(&file).unwrap();
    let mut src = Source::open(&file, FORMAT.encoding).unwrap();
    src.replace_entry("s.txt", b"a\nc\n").unwrap();
    let Source::Classic(ref mut pack) = src else {
        unreachable!()
    };
    pack.remove_file_by_path("old.txt").unwrap();
    pack.upsert_file_by_path("new.txt", b"one\ntwo\n");
    let src = Arc::new(RwLock::new(src));
    let mut worker = Worker::new().unwrap();
    worker.start(src.clone(), FORMAT, Request::Scan(None));
    let Output::List(report) = wait(&mut worker) else {
        panic!("expected list")
    };
    assert_eq!(report.counts, [1, 1, 1, 0]);
    for (path, added, removed) in [("s.txt", 1, 1), ("new.txt", 2, 0), ("old.txt", 0, 1)] {
        worker.start(src.clone(), FORMAT, Request::Preview(path.into()));
        let Output::Lines(diff) = wait(&mut worker) else {
            panic!("expected lines")
        };
        assert_eq!((diff.added, diff.removed), (added, removed));
    }
    worker.start(
        src.clone(),
        FORMAT,
        Request::File {
            path: "s.txt".into(),
            reference: Reference::Original,
            draft: Some("draft\n".into()),
        },
    );
    let Output::Lines(diff) = wait(&mut worker) else {
        panic!("expected lines")
    };
    assert_eq!((diff.added, diff.removed), (1, 2));
    assert_eq!(src.read().unwrap().read_file("s.txt"), b"a\nc\n");
    assert_eq!(std::fs::read(file).unwrap(), original);
}

// Exercise the actual sheet and CPUI file-dialog protocol independently of the
// host menu layout. No native window, file chooser, preferences or live services.
struct Panel {
    app: AradForgeApp,
    open: bool,
}
impl cpui::App for Panel {
    fn ui(&mut self, ui: &mut Ui<'_>) {
        if std::mem::take(&mut self.open) {
            self.app.open_compare(ui);
        }
        self.app.handle_file_dialog_results(ui);
        self.app.render_compare(ui);
    }
}

struct Screen {
    panel: Panel,
    ctx: cpui::Context,
    target: cpui::Offscreen,
    time: Instant,
}
impl Screen {
    fn frame(&mut self) -> cpui::FrameOutput {
        self.time += Duration::from_millis(100);
        self.ctx.input.time = Some(self.time);
        self.ctx.frame(&mut self.target, &mut self.panel)
    }
    fn bounds(&self, label: &str) -> cpui::accesskit::Rect {
        self.ctx
            .accessibility()
            .nodes
            .iter()
            .find_map(|(_, n)| {
                n.bounds()
                    .filter(|_| n.label() == Some(label) || n.value() == Some(label))
            })
            .unwrap_or_else(|| {
                panic!(
                    "missing control {label}: {}",
                    self.panel.app.compare.message
                )
            })
    }
    fn click(&mut self, label: &str) -> cpui::FrameOutput {
        let r = self.bounds(label);
        assert!(r.x1 > r.x0 && r.y1 > r.y0, "zero-sized {label}");
        self.ctx.input.pointer = Some((((r.x0 + r.x1) / 2.) as f32, ((r.y0 + r.y1) / 2.) as f32));
        self.frame();
        self.ctx.input.down = true;
        self.ctx.input.pressed = true;
        self.frame();
        self.ctx.input.down = false;
        self.ctx.input.released = true;
        self.frame()
    }
    fn settle(&mut self) {
        let deadline = Instant::now() + Duration::from_secs(10);
        self.frame();
        while self
            .panel
            .app
            .compare
            .worker
            .as_ref()
            .and_then(Worker::progress)
            .is_some()
        {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(4));
            self.frame();
        }
        self.frame();
        self.frame();
    }
}

#[test]
fn offscreen_same_path_changes_discard_pending_and_displayed_results() {
    let mut app = AradForgeApp::with_prefs(crate::service::UserPrefs::default());
    app.load_source_sync(pack(&[("a.txt", b"applied")]));
    app.select_file("a.txt");
    let mut screen = Screen {
        ctx: cpui::Context::new(app.current_cpui_theme()),
        target: cpui::Offscreen::new(960., 620., 1.).unwrap(),
        panel: Panel { app, open: true },
        time: Instant::now(),
    };
    screen.settle();
    let app = &mut screen.panel.app;
    app.compare.single = true;
    app.editor.set_text("applied".into(), false);
    app.editor.replace_all_text("draft", 10);
    assert!(app.editor.is_dirty());
    let source = app.session.source.clone().unwrap();
    let held = source.write().unwrap();
    app.compare
        .compare_file(&app.session, &app.editor, Reference::Entry("a.txt".into()));
    let version = app.editor.edit_version();
    app.editor.mark_saved();
    assert_eq!(app.editor.edit_version(), version);
    screen.frame();
    drop(held);
    let app = &mut screen.panel.app;
    assert!(app.compare.worker.as_ref().unwrap().progress().is_none());
    assert!(app.compare.document.is_none());
    app.compare
        .compare_file(&app.session, &app.editor, Reference::Entry("a.txt".into()));
    screen.settle();
    assert!(screen.panel.app.compare.diff.is_some());
    let _ = screen.panel.app.session.refresh_selected_file();
    screen.frame();
    assert!(screen.panel.app.compare.diff.is_none());
}

#[test]
fn offscreen_compare_picker_preview_filter_and_source_switch() {
    let dir = tempfile::tempdir().unwrap();
    let baseline = dir.path().join("baseline.pvf");
    write_pack(
        &baseline,
        &[("a.txt", b"before\n"), ("gone.txt", b"gone\n")],
    );
    let mut app = AradForgeApp::with_prefs(crate::service::UserPrefs::default());
    app.load_source_sync(pack(&[("a.txt", b"after\n"), ("new.txt", b"added\n")]));
    app.select_file("a.txt");
    let mut screen = Screen {
        ctx: cpui::Context::new(app.current_cpui_theme()),
        target: cpui::Offscreen::new(960., 620., 1.).unwrap(),
        panel: Panel { app, open: true },
        time: Instant::now(),
    };
    // The sheet slides in across several CPUI frames, even with simulated time.
    for _ in 0..8 {
        screen.frame();
    }
    let (key, _) = screen.click("选择基准包…").file_dialog.unwrap();
    screen.ctx.input.file_dialog = Some((key, vec![baseline.clone()]));
    screen.settle();
    assert_eq!(
        screen.panel.app.compare.report.as_ref().unwrap().counts,
        [1, 1, 1, 0]
    );
    screen.click("更改 1");
    screen.settle();
    assert_eq!(screen.panel.app.compare.filter.hits.len(), 1);
    let entry = screen.bounds("a.txt");
    screen.click("a.txt");
    screen.settle();
    let old = screen.bounds("before");
    let new = screen.bounds("after");
    assert!(entry.x1 < old.x0);
    assert!(old.y0 < new.y0 && new.y1 <= 620. && new.x1 <= 960.);

    screen.ctx.set_text_scale(cpui::TextScale::Fixed(1.5));
    screen.settle();
    let entry = screen.bounds("a.txt");
    let old = screen.bounds("before");
    let new = screen.bounds("after");
    let navigation = screen.bounds("下一处");
    assert!(entry.x1 < old.x0 && navigation.y1 <= old.y0);
    assert!(old.y0 < new.y0 && new.y1 <= 620. && new.x1 <= 960.);
    screen.ctx.set_text_scale(cpui::TextScale::Fixed(1.0));
    screen.settle();

    screen.click("当前文件");
    screen.settle();
    let external = dir.path().join("external.txt");
    std::fs::write(&external, b"external\r\n").unwrap();
    let (key, _) = screen.click("选择文本…").file_dialog.unwrap();
    screen.ctx.input.file_dialog = Some((key, vec![external]));
    screen.settle();
    screen.bounds("external");
    screen.bounds("after");
    let (key, _) = screen.click("选择文本…").file_dialog.unwrap();
    screen
        .panel
        .app
        .load_source_sync(pack(&[("a.txt", b"different")]));
    screen.ctx.input.file_dialog = Some((key, vec![baseline]));
    screen.settle();
    let state = &screen.panel.app.compare;
    assert!(
        state.format.is_none()
            && state.report.is_none()
            && state.diff.is_none()
            && state.worker.as_ref().unwrap().progress().is_none()
    );
}

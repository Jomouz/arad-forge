// SPDX-License-Identifier: GPL-3.0-only
//! Read-only probe: `cargo run --release --example npk_bench -- <Script.pvf> [ImagePacks2]`.
//! `--startup <archive> [ImagePacks2]` stops after the first installed frame;
//! `--library <ImagePacks2>` runs the NPK probe in isolation. Times are microseconds;
//! memory values are bytes. Run in fresh processes and compare checksums before timings.
use std::{
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use arad_forge::{
    core::{
        archive::{Rendered, Source},
        catalog::{categorize_path, dict::CATEGORY_RULES},
        media::ImagePackLibrary,
        text::EncodingChoice,
    },
    service::UserPrefs,
    ui::AradForgeApp,
};

#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

fn main() -> Result<(), String> {
    let mut args = std::env::args_os().skip(1).map(PathBuf::from);
    let first = args.next().expect("pass an archive path");
    if first == Path::new("--library") {
        probe_library(&args.next().expect("pass ImagePacks2"));
    } else if first == Path::new("--startup") {
        let pvf = args.next().expect("pass an archive path");
        probe_workbench(pvf, args.next().as_deref(), true)?;
    } else {
        let packs = args
            .next()
            .unwrap_or_else(|| first.with_file_name("ImagePacks2"));
        probe_workbench(first, Some(&packs), false)?;
        probe_library(&packs);
    }
    Ok(())
}

#[cfg(windows)]
fn memory(stage: &str) {
    use windows_sys::Win32::System::{
        ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX},
        Threading::GetCurrentProcess,
    };
    let mut counters = PROCESS_MEMORY_COUNTERS_EX {
        cb: size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
        ..Default::default()
    };
    // SAFETY: the EX structure extends PROCESS_MEMORY_COUNTERS and cb describes
    // the full writable buffer; the pseudo-handle is valid for the current process.
    let ok = unsafe {
        K32GetProcessMemoryInfo(GetCurrentProcess(), (&raw mut counters).cast(), counters.cb)
    };
    assert_ne!(ok, 0, "{}", std::io::Error::last_os_error());
    println!(
        "{stage}_ws={} {stage}_private={} {stage}_peak_ws={} {stage}_peak_commit={}",
        counters.WorkingSetSize,
        counters.PrivateUsage,
        counters.PeakWorkingSetSize,
        counters.PeakPagefileUsage
    );
}

#[cfg(not(windows))]
fn memory(_: &str) {}

fn probe_workbench(pvf: PathBuf, packs: Option<&Path>, startup_only: bool) -> Result<(), String> {
    let mut app = AradForgeApp::with_prefs(UserPrefs {
        image_packs_dir: packs.map(|p| p.display().to_string()).unwrap_or_default(),
        ..Default::default()
    });
    let mut ctx = cpui::Context::new(app.current_cpui_theme());
    let mut target = cpui::Offscreen::new(1280.0, 800.0, 1.0).unwrap();
    memory("initial");
    let start = Instant::now();
    app.queue_initial_open(pvf);
    loop {
        ctx.frame(&mut target, &mut app);
        if !app.jobs.is_opening() {
            break;
        }
        assert!(
            start.elapsed() < Duration::from_secs(120),
            "PVF load timed out"
        );
        std::thread::sleep(Duration::from_millis(2));
    }
    let ready = start.elapsed();
    let p = app.session.open_profile.ok_or_else(|| {
        app.session
            .logs
            .iter()
            .next_back()
            .cloned()
            .unwrap_or_else(|| "archive did not open".into())
    })?;
    memory("ready");
    let launch = p.started.duration_since(start);
    let tail =
        ready.saturating_sub(launch + p.queue + p.read + p.index_wall + p.handoff + p.install);
    let mounted = app.session.media.packs();
    if let Some(packs) = packs {
        assert_eq!(
            mounted
                .expect("mount ImagePacks2")
                .root()
                .canonicalize()
                .unwrap(),
            packs.canonicalize().unwrap(),
            "different ImagePacks2 auto-mounted"
        );
    }
    let source = app.session.source_clone().expect("no archive");
    let (files, t, kind) = {
        let src = source.read().unwrap();
        let kind = match &*src {
            Source::Classic(_) => "classic",
            Source::Legacy(_) => "legacy",
            Source::Protected(_) => "protected",
            Source::Nkpi(_) => "nkpi",
            Source::Npk(_) => "npk",
        };
        (src.file_count(), src.open_timings(), kind)
    };
    println!(
        "kind={kind} files={files} mounted={} ready={} tree_crc={:08x}",
        mounted.map_or(0, |lib| lib.npk_count()),
        ready.as_micros(),
        index_crc(&app)
    );
    println!(
        "launch={} queue={} read={} index_wall={} tree={} tags={} handoff={} install={} mount={} tail={}",
        launch.as_micros(),
        p.queue.as_micros(),
        p.read.as_micros(),
        p.index_wall.as_micros(),
        p.tree.as_micros(),
        p.tags.as_micros(),
        p.handoff.as_micros(),
        p.install.as_micros(),
        p.mount.as_micros(),
        tail.as_micros()
    );
    println!(
        "parser={:.0} header={:.0} directory={:.0} names={:.0} paths={:.0} encoding={:.0} strings={:.0} links={:.0} lists={:.0} comments={:.0}",
        t.total_ms * 1000.,
        t.header_ms * 1000.,
        t.tree_ms * 1000.,
        t.names_ms * 1000.,
        t.index_ms * 1000.,
        t.encoding_ms * 1000.,
        t.strings_ms * 1000.,
        t.links_ms * 1000.,
        t.lists_ms * 1000.,
        t.comments_ms * 1000.
    );
    // Includes probing, unsuccessful parsers, companion validation and parser cleanup.
    if t.total_ms > 0.0 {
        println!(
            "outside_parser={}",
            p.read
                .saturating_sub(Duration::from_secs_f64(t.total_ms / 1000.))
                .as_micros()
        );
    }
    if startup_only {
        return Ok(());
    }
    // Do not retain a duplicate of every archive path while measuring previews.
    let mut paths = Vec::new();
    let tree = app.session.tree.as_ref().unwrap();
    tree.for_each_dir(|dir, _| {
        tree.for_each_dir_file(dir, |_, s| {
            if s.ends_with(".skl") || (s.starts_with("character/swordman/") && s.ends_with(".ani"))
            {
                paths.push(s.to_owned());
            }
        });
    });
    paths.sort_unstable();
    // Choose the largest ordinary-sized skill script deterministically, outside the timed section.
    let script = {
        let src = source.read().unwrap();
        paths
            .iter()
            .filter(|s| s.ends_with(".skl"))
            .filter_map(|s| src.entry_size(s).map(|n| (n, s)))
            .filter(|(n, _)| *n < 256 * 1024)
            .max()
    };
    if let Some((size, s)) = script {
        app.select_file(s);
        let text = app.editor.text();
        assert!(!text.is_empty());
        let us = redraw_us(&mut app, None);
        println!(
            "size={size} lines={} script={us} script_crc={:08x}",
            app.editor.lines().len(),
            crc32fast::hash(text.as_bytes())
        );
    }
    // Include unsuccessful lookups in the time to the first usable animation.
    let start = Instant::now();
    for path in paths
        .iter()
        .filter(|s| s.starts_with("character/swordman/") && s.ends_with(".ani"))
        .take(32)
    {
        app.select_file(path);
        let Some(anim) = app.session.selected_ani_rendered.as_ref() else {
            continue;
        };
        let frames = anim.frames.len();
        if frames < 3 {
            continue;
        }
        app.active_tab = usize::from(matches!(
            app.session.rendered,
            Some(Rendered::Script { .. } | Rendered::Text { .. })
        ));
        ctx.frame(&mut target, &mut app);
        let preview = start.elapsed().as_micros();
        assert!(
            ctx.accessibility()
                .nodes
                .iter()
                .any(|(_, n)| n.label() == Some("导出当前帧 PNG"))
        );
        let anim = app.session.selected_ani_rendered.as_ref().unwrap();
        if !anim
            .frames
            .iter()
            .any(|f| f.rgba.acquire().as_chunks::<4>().0.iter().any(|p| p[3] > 0))
        {
            continue;
        }
        // A full pixel digest requests even unseen frames. Sample preview
        // memory *before* doing so; the digest must not prewarm redraws either.
        memory("preview");
        let us = redraw_us(&mut app, Some("导出当前帧 PNG"));
        let mut digest = crc32fast::Hasher::new();
        let anim = app.session.selected_ani_rendered.as_ref().unwrap();
        for f in &anim.frames {
            digest.update(&f.rgba.acquire());
        }
        println!(
            "frames={frames} preview={preview} ani={us} ani_crc={:08x}",
            digest.finalize()
        );
        return Ok(());
    }
    println!("frames=0");
    Ok(())
}

fn index_crc(app: &AradForgeApp) -> u32 {
    let tree = app.session.tree.as_ref().unwrap();
    let mut dirs: Vec<(String, usize)> = Vec::with_capacity(tree.dir_count());
    tree.for_each_dir(|dir, count| dirs.push((dir.to_owned(), count)));
    dirs.sort_unstable_by(|a, b| a.0.cmp(&b.0));
    let mut hash = crc32fast::Hasher::new();
    // Check subtree-based counts against the original per-file rules, not
    // another checksum of the same optimized output. Stay outside ready time.
    let mut categories = std::collections::HashMap::<_, usize>::new();
    for (dir, recursive_file_count) in &dirs {
        hash.update(dir.as_bytes());
        hash.update(&recursive_file_count.to_le_bytes());
        for child in tree.dir_subdirs(dir) {
            hash.update(child.as_bytes());
        }
        tree.for_each_dir_file(dir, |label, path| {
            *categories.entry(categorize_path(path)).or_default() += 1;
            hash.update(label.as_bytes());
            hash.update(path.as_bytes());
        });
    }
    let mut expected: Vec<_> = CATEGORY_RULES
        .iter()
        .map(|&(prefix, label)| {
            (
                prefix,
                label,
                categories.get(label).copied().unwrap_or_default(),
            )
        })
        .collect();
    if let Some(&other) = categories.get("其他") {
        expected.push(("", "其他", other));
    }
    assert_eq!(tree.category_counts, expected, "directory category counts");
    for tag in &app.session.tag_index.present_tags {
        hash.update(tag.as_bytes());
    }
    hash.finalize()
}

fn probe_library(dir: &Path) {
    let start = Instant::now();
    let library = ImagePackLibrary::open(dir).expect("mount ImagePacks2");
    let open = start.elapsed().as_micros();
    let start = Instant::now();
    let items = library.search_img_paths("item/", 200);
    let first = start.elapsed().as_micros();
    memory("indexed");
    let stats = library.index_cache_stats();
    println!(
        "cache={} hits={} misses={} scanned={} writes={} busy={} errors={} failed={}",
        stats.enabled,
        stats.hits,
        stats.misses,
        stats.scanned,
        stats.writes,
        stats.busy,
        stats.errors,
        library.failed_index_count()
    );
    let mut digest = crc32fast::Hasher::new();
    let mut search = 0;
    for keyword in [
        "",
        "sprite/",
        "item/",
        "character/",
        "interface/",
        "icon",
        "body",
        "__not_present__",
    ] {
        let start = Instant::now();
        let hits = library.search_img_paths(keyword, 200);
        search += start.elapsed().as_micros();
        for (path, pack) in hits {
            digest.update(path.as_bytes());
            digest.update(pack.as_bytes());
        }
    }
    let mut images = Vec::new();
    let mut decode = 0;
    for (path, pack) in &items {
        let start = Instant::now();
        let result = library.decode_img_frame(path, 0, true);
        decode += start.elapsed().as_micros();
        if let Ok(frame) = result {
            digest.update(&frame.image.rgba);
            digest.update(frame.npk_name.as_bytes());
            images.push((path, pack, frame.total_frames));
            if images.len() == 32 {
                break;
            }
        }
    }
    let start = Instant::now();
    for (path, _, _) in &images {
        std::hint::black_box(library.decode_img_frame(path, 0, true).unwrap());
    }
    let repeat = start.elapsed().as_micros();
    memory("decoded");
    let mut redraw = 0;
    if let Some(&(path, pack, _)) = images.iter().max_by_key(|(_, _, n)| n) {
        let src = Source::open(&library.root().join(pack), EncodingChoice::Auto).unwrap();
        let mut app = AradForgeApp::with_prefs(UserPrefs::default());
        app.load_source_sync(src);
        app.select_file(path);
        assert!(app.session.selected_img.is_some());
        redraw = redraw_us(&mut app, Some("导出 PNG"));
    }
    println!(
        "count={} open={open} first={first} search={search} images={} decode={decode} repeat={repeat} redraw={} crc={:08x}",
        library.npk_count(),
        images.len(),
        redraw,
        digest.finalize()
    );
}

fn redraw_us(app: &mut AradForgeApp, label: Option<&str>) -> u128 {
    let mut ctx = cpui::Context::new(app.current_cpui_theme());
    let mut target = cpui::Offscreen::new(1280.0, 800.0, 1.0).unwrap();
    for _ in 0..6 {
        ctx.frame(&mut target, app);
    }
    if let Some(label) = label {
        assert!(
            ctx.accessibility()
                .nodes
                .iter()
                .any(|(_, n)| n.label() == Some(label))
        );
    }
    let mut times = [0; 31];
    for time in &mut times {
        let start = Instant::now();
        ctx.frame(&mut target, app);
        *time = start.elapsed().as_micros();
    }
    times.sort_unstable();
    times[15]
}

// SPDX-License-Identifier: GPL-3.0-only
use super::*;
use crate::core::media::img::{PAYLOAD_CHECKS, RGBA_DECODES};
use crate::service::{UserPrefs, media::PreviewFrame};
use crate::ui::{ThemeId, widgets::MediaHoverRequest};
use cpui::{Context, Offscreen};
use std::cell::Cell;

// Count actual composites, including any that might be discarded before insertion.
thread_local! {
    pub(super) static BITMAP_BUILDS: Cell<usize> = const { Cell::new(0) };
}

fn animation(side: u32, delays: &[u32]) -> HoverMediaCache {
    BITMAP_BUILDS.set(0);
    let preview = Arc::new(MediaPreview::Ready {
        title: "walk.ani".into(),
        subtitle: String::new(),
        detail: String::new(),
        width: side,
        height: side,
        frames: delays
            .iter()
            .enumerate()
            .map(|(i, &delay_ms)| PreviewFrame {
                rgba: [i as u8, 40, 80, 255].repeat((side * side) as usize).into(),
                delay_ms,
                caption: i.to_string(),
            })
            .collect(),
        is_animation: true,
        is_loop: true,
        can_open_in_pvf: Some("motion/walk.ani".into()),
    });
    build_hover_media_cache(
        "walk.ani".into(),
        None,
        false,
        0,
        preview,
        PreviewOptions::default(),
        0,
    )
}

#[test]
fn hover_composites_only_the_due_frame_and_reuses_it_across_loops() {
    let mut cache = animation(2, &[0, 80, 32]);
    assert_eq!(BITMAP_BUILDS.get(), 0);
    for (now, index, wait, builds) in [
        (0, 0, 24, 1),
        (23, 0, 1, 1),
        (24, 1, 80, 2),
        (103, 1, 1, 2),
        (104, 2, 32, 3),
        (136, 0, 24, 3),
        (160, 1, 80, 3),
    ] {
        assert_eq!(cache.prepare_frame(now), Some(Duration::from_millis(wait)));
        assert_eq!(cache.frame_idx, index);
        let bitmap = cache.cached_bitmap(index).unwrap();
        assert_eq!(bitmap.size(), (6, 6));
        assert_eq!(bitmap.rgba()[0], index as u8);
        assert_eq!(BITMAP_BUILDS.get(), builds);
    }
}

#[test]
fn one_shot_hover_stops_scheduling_and_restarts_on_reentry() {
    let mut cache = animation(4, &[24, 50]);
    let MediaPreview::Ready { is_loop, .. } = Arc::get_mut(&mut cache.preview).unwrap() else {
        unreachable!()
    };
    *is_loop = false;
    assert!(cache.prepare_frame(0).is_some());
    assert!(cache.prepare_frame(24).is_none());
    assert!(cache.prepare_frame(1000).is_none());
    assert_eq!(cache.frame_idx, 1);
    cache.next_frame_ms = 0;
    assert_eq!(cache.prepare_frame(2000), Some(Duration::from_millis(24)));
    assert_eq!(cache.frame_idx, 0);
    assert_eq!(BITMAP_BUILDS.get(), 2);
}

#[test]
fn oversized_loop_rotates_one_slot_and_rebuilds_only_evicted_frames() {
    let side = HOVER_IMAGE_MAX_SIDE;
    let capacity = HOVER_BITMAP_BYTES / (side * side * 4) as usize;
    let count = capacity + 2;
    let mut cache = animation(side, &vec![24; count]);
    for tick in 0..2 * count {
        let now = tick as u64 * 24;
        cache.prepare_frame(now);
        cache.prepare_frame(now + 1);
        let index = tick % count;
        assert_eq!(cache.cached_bitmap(index).unwrap().rgba()[0], index as u8);
        let bytes: usize = cache.bitmaps.iter().map(|(_, bmp)| bmp.rgba().len()).sum();
        assert!(bytes <= HOVER_BITMAP_BYTES);
        if tick == count - 1 {
            assert_eq!(cache.bitmaps.len(), capacity);
            assert!(cache.cached_bitmap(capacity - 1).is_none());
            assert_eq!(BITMAP_BUILDS.get(), count);
        }
    }
    let rotating_frames = count - (capacity - 1);
    assert_eq!(BITMAP_BUILDS.get(), count + rotating_frames);
}

#[test]
fn pin_defers_missing_bitmaps_and_keeps_an_independent_playback_snapshot() {
    let mut cache = animation(4, &[10, 50, 70, 90]);
    let source = Arc::downgrade(&cache.preview);
    cache.prepare_frame(0);
    cache.prepare_frame(24);
    assert_eq!(BITMAP_BUILDS.get(), 2);
    let mut snapshot = cache.pinned_frames().unwrap();
    assert_eq!(BITMAP_BUILDS.get(), 2);
    assert_eq!(cache.bitmaps.len(), 2);
    assert_eq!((cache.frame_idx, cache.next_frame_ms), (1, 74));
    for i in 0..2 {
        let bitmap = snapshot.bitmap(i).unwrap();
        assert!(std::ptr::eq(
            bitmap.rgba(),
            cache.cached_bitmap(i).unwrap().rgba()
        ));
    }
    drop(cache);
    assert!(source.upgrade().is_none());
    assert_eq!(snapshot.len(), 4);
    for (i, delay) in [24, 50, 70, 90].into_iter().enumerate() {
        assert_eq!(snapshot.bitmap(i).unwrap().rgba()[0], i as u8);
        assert_eq!(snapshot.delay(i), Duration::from_millis(delay));
        assert_eq!(BITMAP_BUILDS.get(), (i + 1).max(2));
    }
}

#[test]
fn pager_above_anchor_stays_put_on_unavailable_frames() {
    let mut app = AradForgeApp::with_prefs(UserPrefs::default());
    let mut ctx = Context::new(app.current_cpui_theme());
    let mut target = Offscreen::new(960.0, 720.0, 1.0).unwrap();
    let req = MediaHoverRequest {
        raw_path: "board.img".into(),
        frames: MediaHoverFrames::UiControl(vec![1, 99, 2]),
        anchor: Rect::new(200.0, 660.0, 30.0, 20.0),
    };
    let mut page = |position, index, preview| {
        app.media.hover_cache = Some(build_hover_media_cache(
            req.raw_path.clone(),
            Some(index),
            true,
            app.session.media.preview_revision(),
            preview,
            app.media.viewer.options,
            0,
        ));
        for _ in 0..2 {
            app.media.active_hover = Some(req.clone());
            app.media.hover_page = position;
            ctx.frame(&mut target, &mut app);
        }
        let tree = ctx.accessibility();
        let node = |label| {
            tree.nodes
                .iter()
                .find(|(_, n)| n.label() == Some(label))
                .map(|(_, n)| n)
        };
        let bounds = node("下一张").unwrap().bounds().unwrap();
        assert!(bounds.y1 < f64::from(req.anchor.y));
        (bounds, !node("固定预览").unwrap().is_disabled())
    };
    let ready = animation(4, &[100]).preview;
    let missing = Arc::new(MediaPreview::Unavailable {
        title: "board.img".into(),
        reason: "缺帧".into(),
        can_open_in_pvf: None,
    });
    let (bounds, enabled) = page(0, 1, ready.clone());
    assert!(enabled);
    assert_eq!(page(1, 99, missing), (bounds, false));
    assert_eq!(page(2, 2, ready), (bounds, true));
}

#[test]
fn pin_survives_automatic_pack_refresh_but_not_manual_remount() {
    use crate::core::media::ImagePackLibrary;
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("test.npk"), []).unwrap();
    let mut app = AradForgeApp::with_prefs(UserPrefs::default());
    app.session.mount_image_packs(dir.path()).unwrap();
    let mut ctx = Context::new(app.current_cpui_theme());
    let mut target = Offscreen::new(960.0, 720.0, 1.0).unwrap();
    let mut cache = animation(4, &[100]);
    cache.preview_revision = app.session.media.preview_revision();
    app.media.hover_cache = Some(cache);
    let req = MediaHoverRequest {
        raw_path: "walk.ani".into(),
        frames: MediaHoverFrames::Adjacent(None),
        anchor: Rect::new(120.0, 120.0, 30.0, 20.0),
    };
    let bounds = |ctx: &Context, label: &str| {
        ctx.accessibility()
            .nodes
            .iter()
            .find(|(_, n)| n.label() == Some(label))
            .and_then(|(_, n)| n.bounds())
    };
    for _ in 0..2 {
        app.media.active_hover = Some(req.clone());
        ctx.frame(&mut target, &mut app);
    }
    let pin = bounds(&ctx, "固定预览").unwrap();
    ctx.input.pointer = Some((pin.x0 as f32 + 8.0, pin.y0 as f32 + 8.0));
    for (pressed, released) in [(false, false), (true, false), (false, true)] {
        app.media.active_hover = Some(req.clone());
        ctx.input.pressed = pressed;
        ctx.input.down = pressed;
        ctx.input.released = released;
        ctx.frame(&mut target, &mut app);
    }
    ctx.input.pointer = None;
    let mut visible = |app: &mut AradForgeApp| {
        ctx.frame(&mut target, app);
        bounds(&ctx, "固定预览 · walk.ani").is_some()
    };
    assert!(visible(&mut app));
    app.session
        .install_pack_update(ImagePackLibrary::open(dir.path()).unwrap());
    assert!(
        visible(&mut app),
        "a background refresh discarded a pinned snapshot"
    );
    app.session.mount_image_packs(dir.path()).unwrap();
    assert!(!visible(&mut app));
}

#[test]
fn hover_options_rebuild_only_bitmaps_and_revision_changes_drop_the_source() {
    let mut app = AradForgeApp::with_prefs(UserPrefs::default());
    let mut ctx = Context::new(app.current_cpui_theme());
    let mut target = Offscreen::new(960.0, 620.0, 1.0).unwrap();
    let mut hover = |app: &mut AradForgeApp| {
        app.media.active_hover = Some(MediaHoverRequest {
            raw_path: "walk.ani".into(),
            frames: MediaHoverFrames::Adjacent(None),
            anchor: Rect::new(200.0, 200.0, 30.0, 20.0),
        });
        ctx.frame(&mut target, app);
        ctx.accessibility()
            .nodes
            .iter()
            .any(|(_, node)| node.label() == Some("固定预览"))
    };
    app.theme_id = ThemeId::ZedOneDark;
    let mut cache = animation(4, &[60_000, 60_000]);
    cache.preview_revision = app.session.media.preview_revision();
    let source = Arc::downgrade(&cache.preview);
    app.media.hover_cache = Some(cache);
    hover(&mut app);
    assert!(
        hover(&mut app),
        "pin must be available with just one resident frame"
    );
    app.theme_id = ThemeId::ZedOneLight;
    hover(&mut app);
    assert_eq!(BITMAP_BUILDS.get(), 1);
    app.media.viewer.options.gray = false;
    hover(&mut app);
    assert_eq!(BITMAP_BUILDS.get(), 2);
    app.media.viewer.options.enhance = false;
    hover(&mut app);
    assert_eq!(BITMAP_BUILDS.get(), 3);
    assert!(source.upgrade().is_some());
    app.session.media.clear_cache();
    hover(&mut app);
    // No backing archive: re-resolving the same request cannot produce a bitmap.
    assert!(source.upgrade().is_none());
    let rebuilt = app.media.hover_cache.as_ref().unwrap();
    assert!(rebuilt.bitmaps.is_empty());
    assert_eq!(
        rebuilt.preview_revision,
        app.session.media.preview_revision()
    );
}

fn real_hover() -> (AradForgeApp, Context, Offscreen) {
    use crate::core::{archive::Source, text::EncodingChoice};
    let root = std::path::PathBuf::from(std::env::var_os("ARAD_MEDIA_CLIENT").unwrap());
    let source = Source::open(&root.join("Script.pvf"), EncodingChoice::Auto).unwrap();
    let mut paths =
        source.matching_paths(|s| s.starts_with("character/swordman/") && s.ends_with(".ani"));
    paths.sort_unstable();
    let mut app = AradForgeApp::with_prefs(UserPrefs::default());
    app.session.configured_image_packs = std::env::var_os("ARAD_MEDIA_PACKS").map(Into::into);
    app.load_source_sync(source);
    assert!(app.session.media.packs().is_some());
    let mut ctx = Context::new(app.current_cpui_theme());
    let mut target = Offscreen::new(1280.0, 800.0, 1.0).unwrap();
    for path in paths.into_iter().take(32) {
        app.media.active_hover = Some(MediaHoverRequest {
            raw_path: path,
            frames: MediaHoverFrames::Adjacent(None),
            anchor: Rect::new(200.0, 200.0, 30.0, 20.0),
        });
        BITMAP_BUILDS.set(0);
        RGBA_DECODES.set(0);
        PAYLOAD_CHECKS.set(0);
        ctx.frame(&mut target, &mut app);
        let cache = app.media.hover_cache.as_ref().unwrap();
        let MediaPreview::Ready { frames, .. } = &*cache.preview else {
            continue;
        };
        if frames.len() < 3 || RGBA_DECODES.get() == 0 {
            continue;
        }
        // Don't probe unseen frames when choosing a visible sample.
        assert_eq!(RGBA_DECODES.get(), 1);
        if frames[0]
            .rgba
            .acquire()
            .as_chunks::<4>()
            .0
            .iter()
            .all(|p| p[3] == 0)
        {
            continue;
        }
        assert_eq!(RGBA_DECODES.get(), 1);
        assert_eq!(BITMAP_BUILDS.get(), 1);
        assert_eq!(cache.bitmaps.len(), 1);
        return (app, ctx, target);
    }
    panic!("no visible multi-frame animation found");
}

#[test]
#[ignore = "requires ARAD_MEDIA_CLIENT with Script.pvf and ImagePacks2"]
fn real_ani_hover_builds_one_bitmap_before_pinning() {
    let (app, _, _) = real_hover();
    let cache = app.media.hover_cache.as_ref().unwrap();
    let MediaPreview::Ready { frames, .. } = &*cache.preview else {
        unreachable!()
    };
    let current = cache.cached_bitmap(0).unwrap();
    let first = RGBA_DECODES.get();
    let mut pinned = cache.pinned_frames().unwrap();
    assert_eq!(BITMAP_BUILDS.get(), 1);
    assert_eq!(RGBA_DECODES.get(), first);
    assert_eq!(pinned.len(), frames.len());
    assert!(std::ptr::eq(
        current.rgba(),
        pinned.bitmap(0).unwrap().rgba()
    ));
    println!(
        "frames={} hover_bytes={} pinned_bytes={} edge_checks={} hover_rgba={first} pinned_rgba={}",
        frames.len(),
        current.rgba().len(),
        current.rgba().len(),
        PAYLOAD_CHECKS.get(),
        RGBA_DECODES.get(),
    );
}

// Independent pre-lazy oracle: actually decode all tight sprites first. In
// particular, no planned placements, canvas or pack frame selection are reused.
fn eager_reference(app: &AradForgeApp, limit: usize) -> (u32, u32, Vec<Vec<u8>>) {
    use crate::core::media::{ImgDocument, RgbaSurface, RgbaSurfaceMut, blit_rgba_tinted};
    let packs = app.session.media.packs().unwrap();
    let ani = app.session.selected_ani.as_ref().unwrap();
    let decoded: Vec<_> = ani
        .frames
        .iter()
        .take(limit)
        .map(|f| {
            let (blob, _) = packs.read_img_blob(&f.image_path)?;
            let doc = ImgDocument::parse(&blob).ok()?;
            let image = doc
                .decode_frame_tight(&blob, f.frame_index % doc.frame_count(), 0)
                .ok()?;
            Some((
                f.pos_x.saturating_add(image.key_x),
                f.pos_y.saturating_add(image.key_y),
                image,
                f.rgba,
            ))
        })
        .collect();
    let mut min_x = i32::MAX;
    let mut min_y = i32::MAX;
    let mut max_x = i32::MIN;
    let mut max_y = i32::MIN;
    for (x, y, img, _) in decoded.iter().flatten() {
        min_x = min_x.min(*x);
        min_y = min_y.min(*y);
        max_x = max_x.max(x.saturating_add(img.width as i32));
        max_y = max_y.max(y.saturating_add(img.height as i32));
    }
    let (w, h) = ((max_x - min_x).min(512), (max_y - min_y).min(512));
    let origin = (
        min_x + (max_x - min_x - w) / 2,
        min_y + (max_y - min_y - h) / 2,
    );
    let frames = decoded
        .into_iter()
        .map(|step| {
            let mut rgba = vec![0; (w * h * 4) as usize];
            if let Some((x, y, img, tint)) = step {
                blit_rgba_tinted(
                    &mut RgbaSurfaceMut {
                        rgba: &mut rgba,
                        width: w as usize,
                        height: h as usize,
                    },
                    RgbaSurface {
                        rgba: &img.rgba,
                        width: img.width as usize,
                        height: img.height as usize,
                    },
                    (x - origin.0, y - origin.1),
                    tint,
                );
            }
            rgba
        })
        .collect();
    (w as u32, h as u32, frames)
}

#[test]
#[ignore = "requires ARAD_MEDIA_CLIENT with Script.pvf and ImagePacks2"]
fn real_ani_hover_jump_pin_and_workbench_match_eager_pixels() {
    use crate::core::archive::Rendered;
    let (mut app, mut ctx, mut target) = real_hover();
    let mut cache = app.media.hover_cache.take().unwrap();
    let hover_first = RGBA_DECODES.get();
    let edge_checks = PAYLOAD_CHECKS.get();
    app.clear_media_hover();
    RGBA_DECODES.set(0);
    app.select_file(&cache.path);
    assert_eq!(RGBA_DECODES.get(), 0, "selection is layout only");
    let (w, h, expected) = eager_reference(&app, 48);
    let eager_count = RGBA_DECODES.get();
    let jump = (2..expected.len())
        .rev()
        .find(|&i| expected[i].as_chunks::<4>().0.iter().any(|p| p[3] != 0))
        .expect("visible jump target");
    RGBA_DECODES.set(0);
    cache.frame_idx = jump;
    cache.next_frame_ms = 10_000;
    cache.prepare_frame(0);
    cache.prepare_frame(1);
    assert_eq!(RGBA_DECODES.get(), 1);
    assert!(cache.cached_bitmap(1).is_none());
    let mut pinned = cache.pinned_frames().unwrap();
    let pin_count = RGBA_DECODES.get() - 1;
    assert_eq!(pin_count, 0);
    assert_eq!(pinned.len(), expected.len());
    for i in [0, jump] {
        assert!(std::ptr::eq(
            cache.cached_bitmap(i).unwrap().rgba(),
            pinned.bitmap(i).unwrap().rgba()
        ));
    }
    let MediaPreview::Ready {
        frames,
        width,
        height,
        ..
    } = &*cache.preview
    else {
        unreachable!()
    };
    assert_eq!((*width, *height, frames.len()), (w, h, expected.len()));
    for (i, pixels) in expected.iter().enumerate() {
        assert!(
            frames[i].rgba.acquire().as_slice() == pixels,
            "hover RGBA #{i}"
        );
        let bmp = cache
            .options
            .bitmap((w, h), cache.display_size, pixels)
            .unwrap();
        assert!(
            pinned.bitmap(i).unwrap().rgba() == bmp.rgba(),
            "pin pixels #{i}"
        );
        assert_eq!(
            pinned.delay(i),
            Duration::from_millis(frames[i].delay_ms.into())
        );
    }
    let (vw, vh, viewer) = if app.session.selected_ani.as_ref().unwrap().frames.len() > 48 {
        eager_reference(&app, usize::MAX)
    } else {
        (w, h, expected)
    };
    app.active_tab = usize::from(matches!(
        app.session.rendered,
        Some(Rendered::Script { .. } | Rendered::Text { .. })
    ));
    RGBA_DECODES.set(0);
    ctx.frame(&mut target, &mut app);
    let snapshot = app.media.viewer.cached_export_rgba.clone().unwrap();
    assert_eq!((snapshot.width, snapshot.height), (vw, vh));
    assert!(snapshot.rgba.as_slice() == viewer[0]);
    assert_eq!(RGBA_DECODES.get(), 1);
    app.media.viewer.playing = false;
    app.media.viewer.frame_idx = jump;
    ctx.frame(&mut target, &mut app);
    let selected = app.media.viewer.cached_export_rgba.clone().unwrap();
    app.media.viewer.zoom_idx = 2;
    ctx.frame(&mut target, &mut app);
    app.media.viewer.options.gray = false;
    ctx.frame(&mut target, &mut app);
    app.media.viewer.options.enhance = false;
    ctx.frame(&mut target, &mut app);
    let displayed = app.media.viewer.cached_export_rgba.as_ref().unwrap();
    assert!(Arc::ptr_eq(displayed, &selected));
    assert!(displayed.rgba.as_slice() == viewer[jump]);
    assert!(
        snapshot.rgba.as_slice() == viewer[0],
        "export stays on the captured frame"
    );
    assert_eq!(RGBA_DECODES.get(), 2);
    let anim = app.session.selected_ani_rendered.as_ref().unwrap();
    assert_eq!(anim.frames.len(), viewer.len());
    let mut digest = crc32fast::Hasher::new();
    for (i, reference) in viewer.iter().enumerate() {
        let pixels = anim.frames[i].rgba.acquire();
        assert!(pixels.as_slice() == reference, "viewer RGBA #{i}");
        digest.update(&pixels);
    }
    println!(
        "ani_evidence canvas={w}x{h} frames={} edge_checks={edge_checks} eager_rgba={eager_count} hover_first={hover_first} jump_index={jump} jump_added=1 pin_added={pin_count} pin_matches={} viewer_selection=0 viewer_first=1 viewer_jump_added=1 zoom_added=0 viewer_matches={} crc={:08x}",
        frames.len(),
        pinned.len(),
        viewer.len(),
        digest.finalize()
    );
}

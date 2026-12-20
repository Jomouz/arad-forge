// SPDX-License-Identifier: GPL-3.0-only
use std::fs;
use std::path::Path;
use std::sync::atomic::AtomicU32;

use arad_forge::core::media::{encode_rgba_png, parse_ani, render_ani_frames};
use arad_forge::core::text::{EncodingChoice, parse_json};

use super::{
    JsonValue, McpHostContext, Source, WorkspaceSession, inspect, inspect_media_raw,
    to_json_compact,
};
use crate::cli::args;

#[allow(dead_code)]
#[path = "../../../tests/integration/fixtures.rs"]
mod fixtures;
use fixtures::{
    build_synthetic_npk, build_synthetic_v2_img, build_synthetic_v2_img_with_size, build_test_pack,
};

fn media(argv: &[&str]) -> Result<JsonValue, String> {
    let (_, args) = args::parse(argv)?.unwrap();
    inspect(&args)
}

#[test]
fn direct_npk_reports_fallback_preserves_links_and_never_clobbers() {
    let dir = tempfile::tempdir().unwrap();
    let npk = dir.path().join("sprite_test.npk");
    let output = dir.path().join("frame.png");
    let img = build_synthetic_v2_img();
    fs::write(&npk, build_synthetic_npk(&[("sprite/test/item.img", &img)])).unwrap();
    let base = ["media", npk.to_str().unwrap(), "--img", "test/item.img"];
    let short = media(&["media", npk.to_str().unwrap(), "--img", "item.img"]).unwrap();
    assert_eq!(
        short.get("img").unwrap().get_str("source_npk"),
        Some("sprite_test.npk")
    );
    let mut imprecise = base.to_vec();
    imprecise.extend(["--frame", "9007199254740993"]);
    assert!(media(&imprecise).unwrap_err().contains("--frame"));
    let mut strict = base.to_vec();
    strict.extend(["--strict-frame", "--frame", "70000"]);
    assert!(media(&strict).unwrap_err().contains("70000"));

    let mut export = base.to_vec();
    export.extend([
        "--search",
        "item",
        "--frame",
        "70000",
        "--output",
        output.to_str().unwrap(),
        "--json",
    ]);
    let result = media(&export).unwrap();
    assert_eq!(result.get("search_hits_count").unwrap().as_usize(), Some(1));
    assert!(!to_json_compact(&result).contains("iVBOR"));
    let img = result.get("img").unwrap();
    assert_eq!(
        img.get("requested_frame_index").unwrap().as_usize(),
        Some(70000)
    );
    assert_eq!(img.get("actual_frame_index").unwrap().as_usize(), Some(1));
    assert_eq!(img.get("resolved_frame_index").unwrap().as_usize(), Some(0));
    assert!(img.get_bool("fallback", false));
    assert!(fs::read(&output).unwrap().starts_with(b"\x89PNG\r\n\x1a\n"));
    fs::write(&output, b"existing").unwrap();
    assert!(media(&export).is_err());
    assert_eq!(fs::read(&output).unwrap(), b"existing");
}

#[test]
fn ani_export_targets_the_declared_step_even_beyond_the_playback_cap() {
    let dir = tempfile::tempdir().unwrap();
    let pvf = dir.path().join("Script.pvf");
    let packs = dir.path().join("ImagePacks2");
    fs::create_dir(&packs).unwrap();
    let small = build_synthetic_v2_img();
    let large = build_synthetic_v2_img_with_size(7, 5);
    fs::write(
        packs.join("sprite_test.npk"),
        build_synthetic_npk(&[
            ("sprite/test/small.img", &small),
            ("sprite/test/large.img", &large),
        ]),
    )
    .unwrap();
    let mut ani = String::new();
    for i in 0..129 {
        ani.push_str(&format!("[FRAME{i:03}]\n[IMAGE] `test/small.img` 0\n"));
    }
    ani.push_str(
        "[FRAME129]\n[IMAGE] `test/small.img` 22\n[FRAME130]\n[IMAGE] `test/large.img` 1\n",
    );
    let mut pack = build_test_pack();
    pack.upsert_file_by_path("test.ani", ani.as_bytes());
    pack.save(&pvf, &AtomicU32::new(0)).unwrap();
    let output = dir.path().join("frame.png");
    let base = ["media", pvf.to_str().unwrap(), "--ani", "test.ani"];
    let mut export = base.to_vec();
    export.extend([
        "--search",
        "test/",
        "--limit",
        "1",
        "--frame",
        "130",
        "--strict-frame",
        "--output",
        output.to_str().unwrap(),
    ]);
    let result = media(&export).unwrap();
    assert!(result.get_bool("image_packs_mounted", false));
    assert_eq!(result.get("search_hits_count").unwrap().as_usize(), Some(1));
    let ani = result.get("ani").unwrap();
    let frames = ani.get("frames").unwrap().as_array().unwrap();
    assert_eq!(frames.len(), 32);
    assert_eq!(
        frames.last().unwrap().get("index").unwrap().as_usize(),
        Some(130)
    );
    let rendered = ani.get("rendered_frame").unwrap();
    assert_eq!(rendered.get("frame_index").unwrap().as_usize(), Some(130));
    assert!(!rendered.get_bool("fallback", true));
    assert_eq!(&fs::read(&output).unwrap()[16..20], &7u32.to_be_bytes());

    let mut out_of_range = base.to_vec();
    out_of_range.extend(["--frame", "99999"]);
    let result = media(&out_of_range).unwrap();
    let ani = result.get("ani").unwrap();
    assert_eq!(ani.get("actual_frame_index").unwrap().as_usize(), Some(130));
    assert!(ani.get_bool("fallback", false));
    out_of_range.push("--strict-frame");
    assert!(media(&out_of_range).unwrap_err().contains("99999"));

    let invalid = dir.path().join("invalid.png");
    let mut broken = base.to_vec();
    broken.extend([
        "--frame",
        "129",
        "--image-packs",
        packs.to_str().unwrap(),
        "--output",
        invalid.to_str().unwrap(),
    ]);
    assert!(media(&broken).unwrap_err().contains("22"));
    broken.push("--strict-frame");
    assert!(media(&broken).unwrap_err().contains("22"));
    assert!(!invalid.exists());
}

fn open_npk(path: &Path, entries: &[(&str, &[u8])]) -> WorkspaceSession {
    fs::write(path, build_synthetic_npk(entries)).unwrap();
    let mut session = WorkspaceSession::new_ephemeral();
    session.load_source_sync(Source::open(path, EncodingChoice::Auto).unwrap());
    session
}

fn inspect_mcp(
    session: &mut WorkspaceSession,
    json: &str,
) -> Result<(JsonValue, Option<Vec<u8>>), String> {
    let ctx = McpHostContext {
        session,
        editor_dirty_paths: &[],
        cursor: None,
        mcp_port: None,
        effects: Vec::new(),
    };
    inspect_media_raw(&parse_json(json).unwrap(), &ctx)
}

#[test]
fn mcp_rejects_invalid_media_options_instead_of_silently_defaulting() {
    let mut session = WorkspaceSession::new_ephemeral();
    for (key, json) in [
        ("render_png", r#"{"search":"test","render_png":"false"}"#),
        ("strict_frame", r#"{"search":"test","strict_frame":1}"#),
        ("search", r#"{"search":false,"img_path":"item.img"}"#),
        ("img_path", r#"{"search":"test","img_path":null}"#),
        ("ani_path", r#"{"search":"test","ani_path":["test.ani"]}"#),
        ("limit", r#"{"search":"test","limit":"3"}"#),
        ("limit", r#"{"search":"test","limit":1.5}"#),
        ("limit", r#"{"search":"test","limit":-1}"#),
        ("frame_index", r#"{"search":"test","frame_index":1}"#),
        (
            "frame_index",
            r#"{"img_path":"item.img","frame_index":9007199254740992}"#,
        ),
        (
            "frame_index",
            r#"{"img_path":"item.img","frame_index":0.5}"#,
        ),
        ("frame_index", r#"{"img_path":"item.img","frame_index":-1}"#),
        ("strict_frame", r#"{"search":"test","strict_frame":true}"#),
        ("render_png", r#"{"search":"test","render_png":true}"#),
    ] {
        let err = inspect_mcp(&mut session, json).unwrap_err();
        assert!(err.contains(key), "{json}: {err}");
    }
    // MCP clients may populate the schema defaults even on search-only calls.
    let (meta, png) = inspect_mcp(
        &mut session,
        r#"{"search":"test","frame_index":0,"strict_frame":false,"render_png":false,"limit":40}"#,
    )
    .unwrap();
    assert_eq!(meta.get_str("search_status"), Some("unmounted"));
    assert!(png.is_none());
}

#[test]
fn mcp_allows_combined_metadata_but_requires_one_png_target() {
    let dir = tempfile::tempdir().unwrap();
    let npk = dir.path().join("sprite_test.npk");
    let img = build_synthetic_v2_img();
    let ani = b"[FRAME000]\n[IMAGE] `test/item.img` 1\n";
    let mut session = open_npk(&npk, &[("sprite/test/item.img", &img), ("test.ani", ani)]);
    let (meta, png) = inspect_mcp(
        &mut session,
        r#"{"img_path":"test/item.img","ani_path":"test.ani","frame_index":1,"render_png":false}"#,
    )
    .unwrap();
    assert!(!meta.get("img").unwrap().get_bool("fallback", true));
    assert!(meta.get("ani").unwrap().get_bool("fallback", false));
    assert!(png.is_none());
    let err = inspect_mcp(
        &mut session,
        r#"{"img_path":"test/item.img","ani_path":"test.ani","frame_index":1,"strict_frame":true}"#,
    )
    .unwrap_err();
    assert!(err.contains("strict_frame") && err.contains("ANI"));
    for strict in [false, true] {
        let request = format!(
            r#"{{"img_path":"test/item.img","ani_path":"test.ani","render_png":true,"strict_frame":{strict}}}"#
        );
        let err = inspect_mcp(&mut session, &request).unwrap_err();
        assert!(err.contains("img_path") && err.contains("ani_path") && err.contains("render_png"));
    }
}

#[test]
fn direct_npk_wins_over_auto_mount_but_not_an_explicit_library() {
    let dir = tempfile::tempdir().unwrap();
    let npk = dir.path().join("opened.npk");
    let packs = dir.path().join("ImagePacks2");
    fs::create_dir(&packs).unwrap();
    let img = build_synthetic_v2_img();
    let other = build_synthetic_v2_img_with_size(7, 5);
    let ani = b"[FRAME000]\n[IMAGE] `test/item.img` 1\n[FRAME001]\n[IMAGE] `test/extra.img` 0\n";
    fs::write(
        packs.join("sprite_test.npk"),
        build_synthetic_npk(&[
            ("sprite/test/item.img", &other),
            ("sprite/test/extra.img", &other),
        ]),
    )
    .unwrap();
    let mut session = open_npk(
        &npk,
        &[
            ("sprite/test/item.img", &img),
            // A suffix match is not the exact path referenced by the second step.
            ("sprite/other/test/extra.img", &img),
            ("sprite/test/empty.img", &[]),
            ("test.ani", ani),
        ],
    );
    assert_eq!(session.media.packs_root(), Some(packs.as_path()));
    let query = r#"{"search":"sprite/test/","img_path":"Test\\Item.img","frame_index":1,"render_png":true,"strict_frame":true}"#;
    let (meta, png) = inspect_mcp(&mut session, query).unwrap();
    let hits = meta.get("search_hits").unwrap().as_array().unwrap();
    assert_eq!(hits.len(), 2);
    assert_eq!(hits[0].get_str("npk"), Some("opened.npk"));
    assert_eq!(hits[1].get_str("img_path"), Some("sprite/test/extra.img"));
    assert_eq!(
        meta.get("img").unwrap().get_str("source_npk"),
        Some("opened.npk")
    );
    assert_eq!(&png.unwrap()[16..20], &4u32.to_be_bytes());

    let output = dir.path().join("ani.png");
    let result = media(&[
        "media",
        npk.to_str().unwrap(),
        "--ani",
        "test.ani",
        "--strict-frame",
        "--search",
        "test/",
        "--limit",
        "1",
        "-o",
        output.to_str().unwrap(),
    ])
    .unwrap();
    assert_eq!(&fs::read(output).unwrap()[16..20], &4u32.to_be_bytes());
    let hits = result.get("search_hits").unwrap().as_array().unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].get_str("npk"), Some("opened.npk"));
    let (_, extra) = inspect_mcp(
        &mut session,
        r#"{"ani_path":"test.ani","frame_index":1,"render_png":true,"strict_frame":true}"#,
    )
    .unwrap();
    assert_eq!(&extra.unwrap()[16..20], &7u32.to_be_bytes());
    let (meta, _) = inspect_mcp(&mut session, r#"{"img_path":"test/extra.img"}"#).unwrap();
    assert_eq!(
        meta.get("img").unwrap().get_str("source_npk"),
        Some("sprite_test.npk")
    );

    session.mount_image_packs(&packs).unwrap();
    let (meta, png) = inspect_mcp(&mut session, query).unwrap();
    assert_eq!(
        meta.get("img").unwrap().get_str("source_npk"),
        Some("sprite_test.npk")
    );
    assert_eq!(&png.unwrap()[16..20], &7u32.to_be_bytes());
    let hits = meta.get("search_hits").unwrap().as_array().unwrap();
    assert!(
        hits.iter()
            .all(|hit| hit.get_str("npk") == Some("sprite_test.npk"))
    );
    let (_, png) =
        inspect_mcp(&mut session, r#"{"ani_path":"test.ani","render_png":true}"#).unwrap();
    assert_eq!(&png.unwrap()[16..20], &7u32.to_be_bytes());
}

#[test]
fn ani_png_matches_single_step_playback_crop_and_tint() {
    let dir = tempfile::tempdir().unwrap();
    let npk = dir.path().join("sprite_test.npk");
    let img = build_synthetic_v2_img_with_size(515, 5);
    let ani = b"[FRAME000]\n[IMAGE] `test/wide.img` 1\n[IMAGE POS] -50 70\n[RGBA] 40 90 170 127\n";
    let mut session = open_npk(&npk, &[("sprite/test/wide.img", &img), ("test.ani", ani)]);
    let playback = render_ani_frames(
        &parse_ani(ani, None).unwrap(),
        session.media.packs().unwrap(),
        1,
    )
    .unwrap();
    let expected =
        encode_rgba_png(playback.width, playback.height, &playback.frames[0].rgba).unwrap();
    let (_, png) = inspect_mcp(
        &mut session,
        r#"{"ani_path":"test.ani","render_png":true,"strict_frame":true}"#,
    )
    .unwrap();
    assert_eq!(png.unwrap(), expected);
}

#[test]
fn strict_frame_rejects_a_cyclic_img_link_and_does_not_substitute_an_ani_sprite() {
    let dir = tempfile::tempdir().unwrap();
    let mut img = build_synthetic_v2_img();
    // V2 header + first frame record + Link type: make logical frame 1 point to itself.
    let target = 32 + 36 + 4;
    img[target..target + 4].copy_from_slice(&1i32.to_le_bytes());
    let ani = b"[FRAME000]\n[IMAGE] `test/item.img` 1\n";
    let mut session = open_npk(
        &dir.path().join("sprite_test.npk"),
        &[("sprite/test/item.img", &img), ("test.ani", ani)],
    );
    for request in [
        r#"{"img_path":"test/item.img","frame_index":1,"strict_frame":true}"#,
        r#"{"ani_path":"test.ani","render_png":true,"strict_frame":true}"#,
    ] {
        let err = inspect_mcp(&mut session, request).unwrap_err();
        assert!(err.contains("strict_frame") && err.contains("IMG"), "{err}");
    }
    let (meta, png) =
        inspect_mcp(&mut session, r#"{"ani_path":"test.ani","render_png":true}"#).unwrap();
    assert!(png.is_none());
    let reason = meta.get("ani").unwrap().get_str("rendered_frame").unwrap();
    assert!(reason.contains("test/item.img") && reason.contains('1'));
}

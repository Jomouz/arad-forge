// SPDX-License-Identifier: GPL-3.0-only
use arad_forge::core::archive::Source;
use arad_forge::core::text::EncodingChoice;
use arad_forge::service::UserPrefs;
use arad_forge::ui::AradForgeApp;
use cpui::{Context, Offscreen};

#[test]
fn npk_audio_panel_and_selection_lifecycle() {
    let wav = super::media_audio::pcm_wav();
    let path = std::env::temp_dir().join(format!("arad_ui_audio_{}.npk", std::process::id()));
    std::fs::write(
        &path,
        super::fixtures::build_synthetic_npk(&[("sounds/test.wav", &wav)]),
    )
    .unwrap();
    let mut app = AradForgeApp::with_prefs(UserPrefs::default());
    app.load_source_sync(Source::open(&path, EncodingChoice::Auto).unwrap());
    app.select_file("sounds/test.wav");
    assert!(app.session.selected_audio.is_some());
    let revision = app.session.media_revision;
    let mut target = Offscreen::new(1280.0, 800.0, 1.0).unwrap();
    let mut ctx = Context::new(app.current_cpui_theme());
    for _ in 0..3 {
        ctx.frame(&mut target, &mut app);
    }
    for expected in ["播放", "暂停", "停止"] {
        assert!(
            ctx.accessibility()
                .nodes
                .iter()
                .any(|(_, n)| n.label() == Some(expected)),
            "missing {expected}"
        );
    }
    app.session.close();
    ctx.frame(&mut target, &mut app);
    assert!(app.session.selected_audio.is_none());
    assert_ne!(app.session.media_revision, revision);
    drop(app);
    std::fs::remove_file(path).unwrap();
}

#[test]
#[ignore = "requires ARAD_MEDIA_CLIENT and ARAD_MEDIA_OUTPUT"]
fn real_media_panel_screenshots() {
    let root = std::path::PathBuf::from(std::env::var_os("ARAD_MEDIA_CLIENT").unwrap());
    let out = std::path::PathBuf::from(std::env::var_os("ARAD_MEDIA_OUTPUT").unwrap());
    let mut target = Offscreen::new(1380.0, 860.0, 1.0).unwrap();
    for (name, file, entry) in [
        (
            "40jp-image",
            "ImagePacks2/sprite_character_swordman.NPK",
            "sprite/character/swordman/sm_body.img",
        ),
        (
            "40jp-audio",
            "SoundPacks/sounds_char_fighter.NPK",
            "sounds/char/fighter/ft_1punch.wav",
        ),
    ] {
        let mut app = AradForgeApp::with_prefs(UserPrefs::default());
        app.load_source_sync(Source::open(&root.join(file), EncodingChoice::Auto).unwrap());
        app.select_file(entry);
        let mut ctx = Context::new(app.current_cpui_theme());
        for _ in 0..3 {
            ctx.frame(&mut target, &mut app);
        }
        let shot = target.snapshot();
        let rgba: Vec<u8> = shot
            .pixels
            .iter()
            .flat_map(|&p| [(p >> 16) as u8, (p >> 8) as u8, p as u8, (p >> 24) as u8])
            .collect();
        let png = arad_forge::core::media::encode_rgba_png(shot.width, shot.height, &rgba).unwrap();
        std::fs::write(out.join(format!("{name}.png")), png).unwrap();
    }
}

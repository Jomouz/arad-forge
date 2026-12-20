use arad_forge::{core::script::sound::sound_references, service::sound::SoundDatabase};

#[test]
fn sound_operands_multiline_inline_and_negatives() {
    let text = "[move wav]\n`CLOTH_TOUCH`\n[popup wav] `HELLO` `BYE`\n[weapon wav]\n`WHIP`\n`HIT`\n[sound probability] `ATK` 2 30\n[sound category] 1 `[on destroyobject]` `BREAK` -1\n[name] `CLOTH_TOUCH`\n// [sound] `NO`\n[sound] ``\n[/sound] `NO`\n[file] `music/town.ogg`\n[message] `multiline\n[sound] fake`";
    let lines = text.lines().map(str::to_owned).collect::<Vec<_>>();
    let refs = sound_references(&lines);
    assert_eq!(
        refs.iter().map(|s| s.raw.as_str()).collect::<Vec<_>>(),
        [
            "CLOTH_TOUCH",
            "HELLO",
            "BYE",
            "WHIP",
            "HIT",
            "ATK",
            "BREAK",
            "music/town.ogg"
        ]
    );
    for r in refs {
        assert_eq!(lines[r.line][r.range].trim_matches('`'), r.raw);
    }
}

#[test]
fn sound_xml_graph_entities_weights_groups_composition_and_failures() {
    let db = SoundDatabase::parse(
        r#"<?xml version="1.0"?><AudioTagDatabase>
      <!-- <EFFECT ID="fake" FILE="bad.wav"/> -->
      <Effect ID="A" FILE="sounds\a.wav"/><EFFECT ID="B" FILE="sounds/b&amp;c.ogg"/>
      <EFFECT ID="A" FILE="duplicate.wav"/>
      <RANDOM ID="R"><ITEM TAG="A" PROB="0"/><ITEM TAG="B" PROB="100"/></RANDOM>
      <GROUP ID="G"><ITEM TAG="A" DELAY="10"/><ITEM TAG="R"/></GROUP>
      <COMPOSITION ID="C" IN="A" LOOP="G" OUT="B"/>
      <RANDOM ID="cycle"><ITEM TAG="cycle" PROB="100"/></RANDOM>
      <GROUP ID="empty"/>
      </AudioTagDatabase>"#,
    )
    .unwrap();
    assert_eq!(db.resolve("A", 0).unwrap(), vec![vec!["sounds/a.wav"]]);
    assert_eq!(db.resolve("R", 0).unwrap(), vec![vec!["sounds/b&c.ogg"]]);
    assert_eq!(
        db.resolve("G", 0).unwrap()[0],
        ["sounds/a.wav", "sounds/b&c.ogg"]
    );
    assert_eq!(db.resolve("C", 0).unwrap().len(), 3);
    let windows_absolute_path = format!("{}{}", "C:", "/a.wav");
    for id in [
        "fake",
        "cycle",
        "empty",
        "missing",
        "../a.wav",
        &windows_absolute_path,
    ] {
        assert!(db.resolve(id, 0).is_err(), "{id}");
    }
    for xml in [
        "",
        "<AudioTagDatabase>",
        "<AudioTagDatabase><GROUP></AudioTagDatabase>",
        "<!DOCTYPE x><AudioTagDatabase/>",
    ] {
        assert!(SoundDatabase::parse(xml).is_err());
    }
}

#[test]
fn sound_xml_normalizes_unicode_attributes_and_rejects_unknown_entities() {
    let db = SoundDatabase::parse(
        r#"<AudioTagDatabase><effect id="提示&#x97F3;" file="Sounds/确认&amp;取消.OGG"/></AudioTagDatabase>"#,
    )
    .unwrap();
    assert_eq!(
        db.resolve("提示音", 0).unwrap(),
        vec![vec!["sounds/确认&取消.ogg"]]
    );
    assert!(
        SoundDatabase::parse(
            r#"<AudioTagDatabase><effect id="A" file="&unknown;.ogg"/></AudioTagDatabase>"#,
        )
        .is_err()
    );
}

#[test]
fn sound_library_uses_matching_client_and_preserves_rate() {
    use arad_forge::service::sound::SoundLibrary;
    let root = std::env::temp_dir().join(format!("arad_sound_graph_{}", std::process::id()));
    std::fs::create_dir_all(root.join("SoundPacks")).unwrap();
    std::fs::write(
        root.join("audio.xml"),
        "<AudioTagDatabase><EFFECT ID='CLOTH_TOUCH' FILE='sounds/test.wav'/></AudioTagDatabase>",
    )
    .unwrap();
    let wav = super::media_audio::pcm_wav();
    std::fs::write(
        root.join("SoundPacks/test.NPK"),
        super::fixtures::build_synthetic_npk(&[("sounds/test.wav", &wav)]),
    )
    .unwrap();
    let lib = SoundLibrary::open(&root.join("Script.pvf")).unwrap();
    let audio = lib.decode("CLOTH_TOUCH", 0).unwrap();
    let expected = arad_forge::core::media::audio::decode_audio(&wav).unwrap();
    assert_eq!(audio[0][0].sample_rate, expected.sample_rate);
    assert_eq!(audio[0][0].samples, expected.samples);
    assert!(lib.decode("missing", 0).is_err());
    drop(lib);
    std::fs::remove_dir_all(root).unwrap();
}

#[cfg(windows)]
#[test]
#[ignore = "opens Windows output device at zero volume"]
fn sound_single_shot_stops_at_original_duration() {
    use arad_forge::{
        core::media::audio::{AudioFormat, DecodedAudio},
        service::audio::AudioPlayer,
    };
    use std::{
        sync::Arc,
        time::{Duration, Instant},
    };
    let audio = Arc::new(DecodedAudio {
        format: AudioFormat::Wav,
        channels: 1,
        sample_rate: 22050,
        samples: vec![0; 6615],
    });
    let mut player = AudioPlayer::new(audio).unwrap();
    let start = Instant::now();
    player.play_from(0.0, 0).unwrap();
    std::thread::sleep(Duration::from_millis(90));
    assert!(player.is_playing());
    while player.is_playing() && start.elapsed() < Duration::from_secs(2) {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(!player.is_playing());
    assert!(start.elapsed().as_secs_f64() >= 0.25 && start.elapsed().as_secs_f64() < 0.8);
    std::thread::sleep(Duration::from_millis(350));
    assert!(!player.is_playing(), "must never restart or loop");
    println!("single-shot original rate=22050 duration=0.300s stopped and remained stopped");
}

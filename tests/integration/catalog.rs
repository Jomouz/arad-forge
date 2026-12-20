// SPDX-License-Identifier: GPL-3.0-only
//! Integration tests for CJK auto-detection, mixed-encoding lossless codec,
//! RFC 8259 JSON parser/serializer, `like`/matcher, text soft-wrapping,
//! 3-layer `TagStore` voting, and bundled `PraseInfo.xml`.

use std::collections::HashMap;

use arad_forge::core::archive::Source;
use arad_forge::core::archive::classic::ClassicPack;
use arad_forge::core::archive::classic::compiler::compile;
use arad_forge::core::archive::classic::tables::{StringTable, collect_stringtable_samples};
use arad_forge::core::archive::crypto::CLASSIC_XOR_KEY;
use arad_forge::core::catalog::{
    ArchiveTagIndex, NativeComment, ResolvedTag, TagStore, UserTagRule, clean_bookmark_summary,
    get_prase_dic, normalize_tag,
};
use arad_forge::core::text::detect::{detect_encoding, detect_encoding_profile};
use arad_forge::core::text::mixed::{GBK_MARKER, TextCodec, decode_text_file, encode_text_file};
use arad_forge::core::text::{
    JsonValue, KeywordMatcher, TextEncoding, like, parse_json, soft_wrap, to_json_pretty,
};

#[test]
fn enum_bookmark_index_never_uses_first_row_as_the_field_summary() {
    use arad_forge::core::catalog::summary::{enum_bookmark_index, value_bookmark_summary};
    let comment = "装备类型\r[title name] = 称号\r[amulet] = 项链\r[ring] = 戒指";
    assert_eq!(
        clean_bookmark_summary(comment, 40).as_deref(),
        Some("装备类型")
    );
    assert_eq!(
        value_bookmark_summary(comment, "[amulet]", 40).as_deref(),
        Some("项链")
    );
    assert!(value_bookmark_summary(comment, "16", 40).is_none());
    assert!(value_bookmark_summary(comment, "[unknown]", 40).is_none());
    assert!(clean_bookmark_summary("[title name] = 称号\n[amulet] = 项链", 40).is_none());
    assert!(clean_bookmark_summary("`[active]` 主动\n`[passive]` 被动", 40).is_none());
    assert_eq!(
        clean_bookmark_summary("[consume MP] MP消耗", 40).as_deref(),
        Some("MP消耗")
    );
    let conflict = "[amulet] = 项链\n[amulet] = 称号";
    assert_eq!(enum_bookmark_index(conflict).get("amulet"), Some(&None));
    assert!(value_bookmark_summary(conflict, "[amulet]", 40).is_none());
    assert!(value_bookmark_summary("[amulet] = 项链 [ring] = 戒指", "[amulet]", 40).is_none());
}

#[test]
fn detects_cjk_encodings_accurately() {
    let cn = [
        TextEncoding::CN.encode("地下城与勇士 鬼剑士 装备强化 伤害增加"),
        TextEncoding::CN.encode("攻击速度 释放速度 暴击率 武器精通"),
    ];
    let tw = [
        TextEncoding::TW.encode("地下城與勇士 鬼劍士 裝備強化 傷害增加"),
        TextEncoding::TW.encode("攻擊速度 釋放速度 暴擊率 武器精通"),
    ];
    let kr = [
        TextEncoding::KR.encode("귀검사 웨펀마스터 공격력 증가 스킬"),
        TextEncoding::KR.encode("던전앤파이터 아이템 장비 설명"),
    ];
    let jp = [
        TextEncoding::JP.encode("アラド戦記 鬼剣士 ウェポンマスター 攻撃力増加"),
        TextEncoding::JP.encode("ダンジョンに入場するためのアイテム"),
    ];

    assert_eq!(detect_encoding(&[&cn[0], &cn[1]]), TextEncoding::CN);
    assert_eq!(detect_encoding(&[&tw[0], &tw[1]]), TextEncoding::TW);
    assert_eq!(detect_encoding(&[&kr[0], &kr[1]]), TextEncoding::KR);
    assert_eq!(detect_encoding(&[&jp[0], &jp[1]]), TextEncoding::JP);
}

#[test]
fn mixed_encoding_jps2_us60_and_pua_escape_roundtrip() {
    let codec = TextCodec {
        base: TextEncoding::JP,
        comment: TextEncoding::KR,
    };
    let mut raw = Vec::new();
    raw.extend_from_slice(b"1\t`Arad.rgn`\t// ");
    raw.extend_from_slice(&TextEncoding::KR.encode("아라드 대륙"));
    raw.extend_from_slice(b"\r\n`");
    raw.extend_from_slice(&TextEncoding::JP.encode("アラド戦記"));
    raw.extend_from_slice(b"`\r\n");

    let dec = decode_text_file("region/region.jpn.lst", &raw, codec);
    assert!(dec.roundtrip_ok);
    assert_eq!(dec.escaped_bytes, 0);
    assert!(dec.text.contains("아라드 대륙"));
    assert!(dec.text.contains("アラド戦記"));

    let edited = format!("{}2\t`Heaven.rgn`\t// 천계\r\n", dec.text);
    let encoded = encode_text_file("region/region.jpn.lst", &edited, codec, &raw).unwrap();
    assert!(encoded.starts_with(&raw));
    assert_eq!(
        decode_text_file("region/region.jpn.lst", &encoded, codec).text,
        edited
    );

    let us_codec = TextCodec {
        base: TextEncoding::KR,
        comment: TextEncoding::KR,
    };
    let mut us_raw = Vec::new();
    us_raw.extend_from_slice(b"growtype_name_0>");
    us_raw.extend_from_slice(GBK_MARKER);
    us_raw.extend_from_slice(&TextEncoding::CN.encode("鬼剑士"));
    us_raw.extend_from_slice(b"\r\n");
    let us_dec = decode_text_file("character/character.usa.str", &us_raw, us_codec);
    assert!(us_dec.roundtrip_ok);
    assert!(us_dec.text.contains("鬼剑士"));

    // Stray invalid byte preserved via PUA escape `\u{E0xx}`
    let weird = b"hello \xFF world\r\n";
    let weird_dec = decode_text_file("etc/weird.txt", weird, us_codec);
    assert!(weird_dec.roundtrip_ok);
    assert_eq!(weird_dec.escaped_bytes, 1);
    let weird_enc = encode_text_file("etc/weird.txt", &weird_dec.text, us_codec, weird).unwrap();
    assert_eq!(weird_enc, weird);
}

#[test]
fn changing_ascii_on_a_mixed_line_preserves_original_cjk_bytes() {
    let codec = TextCodec {
        base: TextEncoding::JP,
        comment: TextEncoding::KR,
    };
    let path = "region/region.jpn.lst";
    let mut original = b"1\t`".to_vec();
    original.extend(TextEncoding::JP.encode("アラド戦記"));
    original.extend(b"`\t// ");
    original.extend(TextEncoding::KR.encode("아라드 대륙"));
    original.extend(b"\r\n// ascii\n");
    let shown = decode_text_file(path, &original, codec);
    let edit = shown.text.replacen('1', "123", 1);
    let encoded = encode_text_file(path, &edit, codec, &original).unwrap();
    assert_eq!(&encoded[..3], b"123");
    assert_eq!(&encoded[3..], &original[1..]);
    assert_eq!(decode_text_file(path, &encoded, codec).text, edit);
    let changed = shown
        .text
        .replace("アラド戦記", "ダンジョンと戦記")
        .replace("아라드 대륙", "아라드 장비 설명");
    let expected = [
        b"1\t\x60".as_slice(),
        &TextEncoding::JP.encode("ダンジョンと戦記"),
        b"\x60\t// ",
        &TextEncoding::KR.encode("아라드 장비 설명"),
        b"\r\n// ascii\n",
    ]
    .concat();
    let encoded = encode_text_file(path, &changed, codec, &original).unwrap();
    assert_eq!(encoded, expected);
    assert_eq!(decode_text_file(path, &encoded, codec).text, changed);
    assert!(encode_text_file(path, &format!("{edit}🚀"), codec, &original).is_err());
}

#[test]
fn bom_utf16_keeps_endianness_and_rejects_invalid_input() {
    let codec = TextCodec {
        base: TextEncoding::KR,
        comment: TextEncoding::KR,
    };
    for bom in [[0xff, 0xfe], [0xfe, 0xff]] {
        let big = bom[0] == 0xfe;
        let wire = |text: &str| {
            let mut data = bom.to_vec();
            for unit in text.encode_utf16() {
                data.extend(if big {
                    unit.to_be_bytes()
                } else {
                    unit.to_le_bytes()
                });
            }
            data
        };
        let text = "勇士\r\n아라드\n日本語\0";
        let original = wire(text);
        let decoded = decode_text_file("script.txt", &original, codec);
        assert_eq!(decoded.text, text);
        assert!(decoded.roundtrip_ok);
        let edited = text.replacen("勇士", "🚀", 1);
        assert_eq!(
            encode_text_file("script.txt", &edited, codec, &original).unwrap(),
            wire(&edited)
        );
        let mut malformed = original;
        malformed.push(0xff);
        assert!(!decode_text_file("script.txt", &malformed, codec).roundtrip_ok);
        assert!(encode_text_file("script.txt", &edited, codec, &malformed).is_err());
    }
}

#[test]
fn json_parser_bom_surrogates_roundtrip_and_errors() {
    let input =
        "\u{FEFF}{\"emoji\":\"\\uD83D\\uDE80\",\"n\":42,\"ok\":true,\"arr\":[1,null,\"a\\nb\"]}";
    let val = parse_json(input).expect("parse json");
    assert_eq!(val.get_str("emoji"), Some("🚀"));
    assert_eq!(val.get("n").and_then(JsonValue::as_usize), Some(42));
    assert!(val.get_bool("ok", false));

    let pretty = to_json_pretty(&val);
    let reparsed = parse_json(&pretty).expect("reparse pretty json");
    assert_eq!(reparsed, val);

    assert!(parse_json("{\"a\":1} trailing").is_err());
    assert!(parse_json("{\"a\":\"unclosed").is_err());
}

#[test]
fn like_wildcard_and_keyword_matcher() {
    assert!(like("swordman_skill", "sword*skill"));
    assert!(like("abc", "a?c"));
    assert!(!like("abbc", "a?c"));
    assert!(like("anything", "*"));

    let m = KeywordMatcher::new("Ghost", false, false);
    assert!(m.matches("skill/swordman/ghostslash.skl"));
    assert!(!m.matches("skill/mage/fireball.skl"));

    let start_m = KeywordMatcher::new("skill/", true, false);
    assert!(start_m.matches("skill/a.skl"));
    assert!(!start_m.matches("etc/skill/a.skl"));
}

#[test]
fn tag_store_loads_bundled_entries_votes_and_prase_info_loads() {
    assert_eq!(normalize_tag(" [/HP\t· MAX] "), "hp max");
    let store = TagStore::from_tsv(include_str!("../../assets/tag_comments.tsv"));
    assert_eq!(store.library_entry_count(), 5604);
    assert!(
        store
            .library_entries()
            .values()
            .flatten()
            .all(|entry| entry.authors.is_empty())
    );
    assert!(get_prase_dic("map/test.map").is_some());

    let custom = TagStore::from_tsv(
        "hp max\t0\t1\t角色生命\t\nonly_chr\t0\t1\t角色专属\t\nhp max\t0\t2\t怪物生命\t\n",
    );
    let tags = vec!["[hp max]".to_owned(), "[only_chr]".to_owned()];
    assert_eq!(custom.vote_file_type(&tags), Some(1));
    let resolved = custom.resolve_for_file("a.chr", "v1", &tags, &HashMap::new());
    assert_eq!(resolved[0].primary_comment(), Some("角色生命"));
}

#[test]
fn bundled_shop_package_bookmark_is_consistent_for_lookup_and_export() {
    use arad_forge::core::catalog::annotations::AnnotationProfile;

    let path = "etc/newcashshop.etc";
    let store = TagStore::from_tsv(include_str!("../../assets/tag_comments.tsv"));
    let expected = "商城礼包列表，包括时装礼包等商品。";
    for file in [Some(path), None] {
        let resolved = store.resolve_single_for_path(file, "v1", "package", vec![]);
        let expected = if file.is_some() { expected } else { "礼包" };
        assert_eq!(resolved.primary_comment(), Some(expected));
    }

    let resolved = store.resolve_for_file(path, "v1", &["[package]".into()], &HashMap::new());
    assert_eq!(resolved[0].primary_comment(), Some(expected));
    assert_eq!(resolved[0].prase_comment.as_deref(), Some("商城礼包"));

    let exported = AnnotationProfile::default().export_full_library_json(&store);
    let (profile, _) = AnnotationProfile::from_json_str(&exported).unwrap();
    let exported_rule = profile
        .tag_bookmarks
        .iter()
        .find(|rule| rule.tag == "package" && rule.file_type.as_deref() == Some("etc"))
        .unwrap();
    assert_eq!(exported_rule.comment, expected);
}

#[test]
fn bundled_room_and_job_bookmarks_match_their_script_scopes() {
    use arad_forge::core::catalog::{dict::infer_file_type_from_path, file_type_id_to_ext};
    let store = TagStore::from_tsv(include_str!("../../assets/tag_comments.tsv"));
    for (ft, ext) in [
        (6, "dgn"),
        (10, "map"),
        (28, "co"),
        (41, "twn"),
        (45, "rgn"),
    ] {
        assert_eq!(file_type_id_to_ext(ft), Some(ext));
        assert_eq!(infer_file_type_from_path(&format!("test.{ext}")), Some(ft));
    }
    for (path, tag, expected) in [
        ("a.dgn", "greed", "副本小地图的房间连接码"),
        ("a.dgn", "size", "副本小地图尺寸（列数、行数）"),
        ("a.dgn", "name", "地下城名称"),
        ("a.map", "greed", "房间出入口方向码"),
        ("a.twn", "entering title", "进入城镇时的标题动画"),
        ("a.etc", "fighter", "格斗家（女）"),
        ("a.etc", "at_fighter", "格斗家（男）"),
        ("a.shp", "at gunner", "神枪手（女）"),
        ("a.co", "at mage", "魔法师（男）"),
        ("a.co", "witch", "魔道学者"),
        ("a.co", "summoner", "召唤师"),
        ("a.equ", "creator mage", "缔造者"),
    ] {
        let tags = [format!("[{tag}]")];
        let batch = store.resolve_for_file(path, "v", &tags, &HashMap::new());
        let single = store.resolve_single_for_path(Some(path), "v", tag, vec![]);
        assert_eq!(batch[0].library_comment, single.library_comment);
        let text = single.primary_comment().unwrap();
        assert_eq!(
            clean_bookmark_summary(text, 80).as_deref(),
            Some(expected),
            "{path} [{tag}]"
        );
        if tag == "greed" {
            for letter in 'A'..='P' {
                assert!(text.contains(&format!("{letter}{letter}")));
            }
        }
    }
}

#[test]
fn soft_wrap_breaks_long_unbreakable_runs() {
    let wrapped = soft_wrap(&"A".repeat(100), 20);
    for line in wrapped.lines() {
        assert!(line.chars().count() <= 20, "line too long: {line}");
    }
    assert!(wrapped.lines().count() >= 5);
}

#[test]
fn hybrid_kr_jp_cn_stringtable_auto_decodes_and_preserves_raw_bytes_losslessly() {
    let raw_entries: Vec<Vec<u8>> = vec![
        b"[name]".to_vec(),
        TextEncoding::KR.encode("숄더 태클"),
        TextEncoding::KR.encode("베놈 마인"),
        TextEncoding::KR.encode("슈퍼아머"),
        TextEncoding::KR.encode("권투글러브 사용 가능"),
        TextEncoding::JP.encode("攻撃集中!!"),
        TextEncoding::JP.encode(
            "1体の敵を掴み、数回攻撃して物理ダメージを与え、空中に投げた後、跳躍してボディースラムをかける。",
        ),
        TextEncoding::JP.encode("アラド戦記"),
        TextEncoding::CN.encode("地下城与勇士 强化券"),
    ];

    let count = raw_entries.len();
    let base_offset = count * 4 + 4;
    let mut bin = Vec::new();
    bin.extend_from_slice(&(count as u32).to_le_bytes());
    let mut acc = 0usize;
    for r in &raw_entries {
        bin.extend_from_slice(&((base_offset + acc) as u32).to_le_bytes());
        acc += r.len();
    }
    bin.extend_from_slice(&((base_offset + acc) as u32).to_le_bytes());
    for r in &raw_entries {
        bin.extend_from_slice(r);
    }

    let samples = collect_stringtable_samples(&bin, 100);
    let prof = detect_encoding_profile(&samples);
    assert!(matches!(prof.primary, TextEncoding::KR | TextEncoding::JP));
    assert!(prof.secondary.is_some());

    let mut st = StringTable::new(prof.primary);
    st.load(&bin, prof.primary, true)
        .expect("load hybrid table");

    assert_eq!(st.get(0), "[name]");
    assert_eq!(st.get(1), "숄더 태클");
    assert_eq!(st.get(5), "攻撃集中!!");
    assert!(
        st.get(6)
            .contains("1体の敵を掴み、数回攻撃して物理ダメージを与え")
    );
    assert_eq!(st.get(8), "地下城与勇士 强化券");
    assert_eq!(st.get_index("숄더 태클"), Some(1));
    assert_eq!(st.get_index("攻撃集中!!"), Some(5));
    assert_eq!(st.get_index("地下城与勇士 强化券"), Some(8));
}

#[test]
fn tag_store_isolates_file_types_and_prevents_quest_or_nut_leakage() {
    let store = TagStore::load();
    let tags = vec![
        "[type]".to_owned(),
        "[icon]".to_owned(),
        "[name]".to_owned(),
        "[consume MP]".to_owned(),
        "[growtype maximum level]".to_owned(),
        "[local]".to_owned(),
    ];

    let skl = store.resolve_for_file(
        "skill/mage/armormasterycloth.skl",
        "v1",
        &tags,
        &HashMap::new(),
    );
    let skl_type = skl.iter().find(|r| r.norm == "type").unwrap();
    let skl_cmt = skl_type.primary_comment().expect("skill [type] comment");
    assert!(skl_cmt.contains("技能类型"));
    assert!(!skl_cmt.contains("任务完成条件"));

    let skl_local = skl.iter().find(|r| r.norm == "local").unwrap();
    assert!(skl_local.primary_comment().is_none());

    let mp = skl.iter().find(|r| r.norm == "consume mp").unwrap();
    let mp_summary = clean_bookmark_summary(mp.primary_comment().unwrap(), 32).unwrap();
    assert!(mp_summary.contains("MP消耗"));

    let gml = skl
        .iter()
        .find(|r| r.norm == "growtype maximum level")
        .unwrap();
    assert!(
        !gml.primary_comment()
            .unwrap()
            .starts_with("growtype最高水平")
    );

    let shp = store.resolve_for_file("itemshop/equipmentshop6.shp", "v1", &tags, &HashMap::new());
    let shp_type = shp.iter().find(|r| r.norm == "type").unwrap();
    assert!(shp_type.primary_comment().unwrap().contains("商店类型"));

    let qst = store.resolve_for_file("n_quest/main.qst", "v1", &tags, &HashMap::new());
    let qst_type = qst.iter().find(|r| r.norm == "type").unwrap();
    assert!(qst_type.primary_comment().unwrap().contains("任务完成条件"));
}

#[test]
fn comment_priority_user_then_korean_native_then_library_and_hybrid_harvest() {
    // 1. Direct priority check: User > Korean Native > Library > PraseInfo
    let with_korean = ResolvedTag {
        tag: "[cool time]".into(),
        norm: "cool time".into(),
        user_comment: None,
        library_comment: Some("内置中文：冷却时间".into()),
        prase_comment: Some("PraseInfo 冷却".into()),
        native_comments: vec![
            NativeComment {
                lang: "中",
                text: "普通中文原生注释".into(),
                count: 10,
            },
            NativeComment {
                lang: "韩",
                text: "스킬 쿨타임 (ms)".into(),
                count: 2,
            },
        ],
    };
    assert_eq!(with_korean.korean_comment(), Some("스킬 쿨타임 (ms)"));
    assert_eq!(with_korean.primary_comment(), Some("스킬 쿨타임 (ms)"));
    assert_eq!(with_korean.primary_source(true), "korean_native");
    assert_eq!(
        with_korean.primary_comment_with_pref(false),
        Some("内置中文：冷却时间")
    );

    let mut with_user = with_korean;
    with_user.user_comment = Some("用户校准：冷却毫秒".into());
    assert_eq!(with_user.primary_comment(), Some("用户校准：冷却毫秒"));
    assert_eq!(with_user.primary_source(true), "user");

    // 2. Hybrid ClassicPack (non-empty StringTable.bin + binary .skl + plain-text .skl with Korean `//` comment)
    let mut st = StringTable::new(TextEncoding::UTF8);
    let bin_skl = compile(&mut st, "#PVF_File\n[cool time]\n\t1.5\n").expect("compile bin skl");
    let st_bytes = st.create_string_table();
    let plain_korean_skl = "// 스킬 쿨타임\n[cool time]\n\t6000\n".as_bytes();
    let pack = ClassicPack::from_memory_files(
        b"fa08bf71-4395-6a4b-a3e3-2617c9fee116".to_vec(),
        1,
        CLASSIC_XOR_KEY,
        TextEncoding::UTF8,
        &[
            ("stringtable.bin", &st_bytes),
            ("skill/swordman/ghostslash.skl", &bin_skl),
            ("skill/swordman/plain_note.skl", plain_korean_skl),
        ],
    );

    let src = Source::Classic(pack);
    let tag_idx = ArchiveTagIndex::build(&src);
    let natives = tag_idx.native_comments_for(Some("skill/swordman/ghostslash.skl"), "cool time");
    assert!(
        natives
            .iter()
            .any(|n| n.lang == "韩" && n.text.contains("쿨타임")),
        "expected harvested Korean comment in hybrid ClassicPack: {natives:?}"
    );

    let mut store = TagStore::load();
    store.sync_user_rules(&[]);
    let resolved_korean = store.resolve_single_for_path(
        Some("skill/swordman/ghostslash.skl"),
        &tag_idx.version_key,
        "cool time",
        natives.clone(),
    );
    assert_eq!(resolved_korean.primary_source(true), "korean_native");
    assert!(
        resolved_korean
            .primary_comment()
            .unwrap()
            .contains("쿨타임")
    );

    // User rule overrides Korean original comment
    store.sync_user_rules(&[UserTagRule {
        tag: "cool time".into(),
        scope: "*".into(),
        file_type: Some("skl".into()),
        comment: "我的冷却书签".into(),
    }]);
    let resolved_user = store.resolve_single_for_path(
        Some("skill/swordman/ghostslash.skl"),
        &tag_idx.version_key,
        "cool time",
        natives,
    );
    assert_eq!(resolved_user.primary_source(true), "user");
    assert_eq!(resolved_user.primary_comment(), Some("我的冷却书签"));
}

// SPDX-License-Identifier: GPL-3.0-only
//! Canonical PVF directory categories, FileType metadata, script magic helpers,
//! and `PraseInfo.xml` section description / group-length rules.

use std::collections::HashMap;
use std::sync::OnceLock;

use crate::core::text::search::like;

const BUNDLED_XML: &str =
    include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/assets/PraseInfo.xml"));

/// Ordered `(prefix, zh_note)` rules matching `pvfUtility` explorer annotations.
pub const CATEGORY_RULES: &[(&str, &str)] = &[
    ("character/", "角色"),
    ("aicharacter/", "APC"),
    ("monster/", "怪物"),
    ("npc/", "NPC"),
    ("creature/", "宠物"),
    ("passiveobject/", "被动对象"),
    ("dungeon/", "副本"),
    ("n_quest/", "任务"),
    ("quest/", "任务"),
    ("skill/", "技能"),
    ("stackable/", "消耗品"),
    ("equipment/", "装备"),
    ("avatar/", "时装"),
    ("aura/", "光环"),
    ("cashshop/", "商城"),
    ("itemshop/", "NPC商店"),
    ("map/", "地图"),
    ("commonmap/", "公共地图"),
    ("stagemap/", "阶段图"),
    ("town/", "城镇"),
    ("worldmap/", "副本接口"),
    ("region/", "区域"),
    ("ui/", "界面"),
    ("chatemoticon/", "表情"),
    ("animation/", "动画"),
    ("particle/", "粒子特效"),
    ("adventurerstory/", "冒险团"),
    ("appendage/", "附加状态"),
    ("aradadventure/", "阿拉德冒险"),
    ("cinematic/", "过场动画"),
    ("clientonly/", "客户端配置"),
    ("common/", "通用"),
    ("contents/", "内容"),
    ("cos/", "配置脚本"),
    ("data/", "数据"),
    ("dmarket/", "装扮市场"),
    ("event/", "活动"),
    ("etc/", "杂项文件"),
    ("live/", "线上活动"),
    ("mission/", "使命任务"),
    ("skin/", "皮肤特效"),
    ("string/", "字符串表"),
    ("list/", "列表"),
    ("sqr/", "SQR脚本"),
    ("pvp_mission/", "PVP任务"),
    ("localization/", "本地化"),
];

/// Canonical mapping between `PvfTabComments.bin` `FileType` IDs and lowercase script extensions.
const FILE_TYPES: &[(i32, &str)] = &[
    (0, "equ"),
    (1, "ani"),
    (2, "act"),
    (3, "stk"),
    (4, "obj"),
    (6, "dgn"),
    (9, "atk"),
    (10, "map"),
    (11, "mob"),
    (12, "ptl"),
    (14, "qst"),
    (15, "skl"),
    (16, "ui"),
    (21, "aic"),
    (22, "shp"),
    (24, "npc"),
    (26, "etc"),
    (28, "co"),
    (29, "nut"),
    (30, "cre"),
    (41, "twn"),
    (45, "rgn"),
    (48, "chr"),
    (49, "wdm"),
];

/// Display options for file-type scoped tag bookmark selectors.
pub const KNOWN_FILE_TYPE_EXTS: &[(&str, &str)] = &[
    ("", "通用（所有文件）"),
    ("skl", "技能 (.skl)"),
    ("equ", "装备 (.equ)"),
    ("stk", "消耗品 (.stk)"),
    ("mob", "怪物 (.mob)"),
    ("npc", "NPC (.npc)"),
    ("qst", "任务 (.qst)"),
    ("ani", "动画 (.ani)"),
    ("act", "动作 (.act)"),
    ("obj", "对象 (.obj)"),
    ("atk", "攻击 (.atk)"),
    ("map", "地图 (.map)"),
    ("dgn", "副本 (.dgn)"),
    ("twn", "城镇 (.twn)"),
    ("rgn", "区域 (.rgn)"),
    ("co", "客户端配置 (.co)"),
    ("shp", "商店 (.shp)"),
    ("chr", "角色 (.chr/.lay)"),
    ("cre", "宠物 (.cre)"),
    ("aic", "APC (.aic)"),
    ("etc", "杂项 (.etc)"),
    ("nut", "SQR脚本 (.nut)"),
    ("ui", "界面 (.ui)"),
];

/// Returns the category display label for a normalized lowercase path.
pub fn categorize_path(path_lower: &str) -> &'static str {
    for &(prefix, note) in CATEGORY_RULES {
        if path_lower.starts_with(prefix) {
            return note;
        }
    }
    "其他"
}

/// Returns the built-in base directory note from the 38 canonical `CATEGORY_RULES`
/// for a normalized top-level directory path.
pub fn builtin_dir_note(dir_path_lower: &str) -> Option<&'static str> {
    let key = normalize_rel_path(dir_path_lower);
    if key.is_empty() || key.contains('/') {
        return None;
    }
    for &(prefix, note) in CATEGORY_RULES {
        if prefix.trim_end_matches('/') == key && !note.is_empty() {
            return Some(note);
        }
    }
    None
}

/// Normalizes a relative archive path (`\` -> `/`, trimmed of leading/trailing `/`, lowercase).
pub fn normalize_rel_path(raw: &str) -> String {
    raw.trim()
        .replace('\\', "/")
        .trim_matches('/')
        .to_ascii_lowercase()
}

/// Extracts a lowercase file extension (without leading `.`) from a PVF path.
pub fn extract_path_ext(path_lower: &str) -> Option<&str> {
    let file = path_lower.rsplit(['/', '\\']).next()?;
    let (stem, ext) = file.rsplit_once('.')?;
    if stem.is_empty() || ext.is_empty() {
        None
    } else {
        Some(ext)
    }
}

/// Maps a canonical `PvfTabComments.bin` `FileType` ID back to a lowercase script extension.
pub fn file_type_id_to_ext(ft: i32) -> Option<&'static str> {
    FILE_TYPES
        .iter()
        .find_map(|&(id, ext)| (id == ft).then_some(ext))
}

/// Maps PVF script file extensions to the canonical `PvfTabComments.bin` `FileType` IDs.
pub fn infer_file_type_from_path(path_lower: &str) -> Option<i32> {
    let ext = extract_path_ext(path_lower)?;
    let lower = ext.to_ascii_lowercase();
    if lower == "lay" {
        return Some(48);
    }
    FILE_TYPES
        .iter()
        .find_map(|&(id, e)| (e == lower).then_some(id))
}

/// Shared extension policy: script, named, comment sample, text sample.
const EXTENSION_ROLES: &[(&str, u8)] = &[
    (".act", 13),
    (".ai", 13),
    (".aic", 3),
    (".als", 13),
    (".ani", 13),
    (".apt", 5),
    (".atk", 13),
    (".chr", 15),
    (".cre", 3),
    (".dgn", 15),
    (".equ", 15),
    (".etc", 13),
    (".lay", 1),
    (".lst", 12),
    (".map", 15),
    (".mob", 15),
    (".npc", 15),
    (".nut", 8),
    (".obj", 15),
    (".pet", 3),
    (".ptl", 1),
    (".pvp", 5),
    (".qst", 15),
    (".rdg", 5),
    (".rgn", 3),
    (".shp", 7),
    (".skl", 15),
    (".stk", 15),
    (".str", 8),
    (".tow", 5),
    (".twn", 3),
    (".txt", 8),
    (".ui", 13),
    (".wdm", 1),
    (".xml", 8),
];

fn has_extension_role(path: &str, role: u8) -> bool {
    let Some(ext) = extract_path_ext(path) else {
        return false;
    };
    EXTENSION_ROLES
        .iter()
        .any(|(suffix, roles)| roles & role != 0 && ext.eq_ignore_ascii_case(&suffix[1..]))
}
pub fn is_plain_script_ext(path: &str) -> bool {
    has_extension_role(path, 1)
}
pub fn is_named_script_ext(path: &str) -> bool {
    has_extension_role(path, 2)
}
pub fn is_comment_sample_ext(path: &str) -> bool {
    has_extension_role(path, 4)
}
pub fn is_sample_text_ext(path: &str) -> bool {
    has_extension_role(path, 8)
}

/// Shared upper bound for plain-text search and tag/comment collection.
pub const MAX_PLAIN_TEXT_BYTES: usize = 2 * 1024 * 1024;

/// Checks whether raw payload starts with Classic PVF binary script magic `0xB0 0xD0`.
#[inline]
pub fn is_classic_script_magic(bytes: &[u8]) -> bool {
    bytes.len() >= 2 && bytes[0] == 0xB0 && bytes[1] == 0xD0
}

// ---------------------------------------------------------------------------
// `PraseInfo.xml` legacy section description & group-length dictionary
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub struct SectionInfo {
    pub description: String,
    pub group_length: usize,
}

type RuleList = Vec<(String, HashMap<String, SectionInfo>)>;

fn prase_rules() -> &'static RuleList {
    static RULES: OnceLock<RuleList> = OnceLock::new();
    RULES.get_or_init(|| {
        if let Ok(exe) = std::env::current_exe()
            && let Some(dir) = exe.parent()
        {
            let external = dir.join("PraseInfo.xml");
            if let Ok(text) = std::fs::read_to_string(&external) {
                let parsed = parse_prase_xml(&text);
                if !parsed.is_empty() {
                    return parsed;
                }
            }
        }
        parse_prase_xml(BUNDLED_XML)
    })
}

/// Returns the first `PraseInfo.xml` section dictionary whose file pattern matches `file_name`.
pub fn get_prase_dic(file_name: &str) -> Option<&'static HashMap<String, SectionInfo>> {
    for (pattern, map) in prase_rules() {
        if like(file_name, pattern) {
            return Some(map);
        }
    }
    None
}

fn parse_prase_xml(xml: &str) -> RuleList {
    let stripped = strip_xml_comments(xml);
    let mut out: RuleList = Vec::new();
    let mut index_by_pattern: HashMap<String, usize> = HashMap::new();

    let mut rest = stripped.as_str();
    while let Some(start) = rest.find("<Section") {
        rest = &rest[start + "<Section".len()..];
        let Some(end) = find_xml_tag_end(rest) else {
            break;
        };
        let tag_body = &rest[..end];
        rest = &rest[end + 1..];

        let file = extract_attr(tag_body, "File");
        let section_name = extract_attr(tag_body, "SectionName").to_ascii_lowercase();
        if file.is_empty() || section_name.is_empty() {
            continue;
        }
        let description = extract_attr(tag_body, "Description");
        let group_length = extract_attr(tag_body, "GroupLength")
            .parse::<usize>()
            .unwrap_or(0);

        let entry_idx = if let Some(&idx) = index_by_pattern.get(&file) {
            idx
        } else {
            let idx = out.len();
            index_by_pattern.insert(file.clone(), idx);
            out.push((file, HashMap::new()));
            idx
        };
        out[entry_idx].1.insert(
            section_name,
            SectionInfo {
                description,
                group_length,
            },
        );
    }
    out
}

fn find_xml_tag_end(s: &str) -> Option<usize> {
    let mut in_quote = false;
    for (i, b) in s.bytes().enumerate() {
        match b {
            b'"' => in_quote = !in_quote,
            b'>' if !in_quote => return Some(i),
            _ => {}
        }
    }
    None
}

fn strip_xml_comments(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(start) = rest.find("<!--") {
        out.push_str(&rest[..start]);
        rest = &rest[start + 4..];
        if let Some(end) = rest.find("-->") {
            rest = &rest[end + 3..];
        } else {
            return out;
        }
    }
    out.push_str(rest);
    out
}

fn extract_attr(tag: &str, name: &str) -> String {
    let needle = format!("{name}=\"");
    let bytes = tag.as_bytes();
    let mut search_from = 0usize;
    while let Some(rel) = tag[search_from..].find(&needle) {
        let pos = search_from + rel;
        let boundary_ok = pos == 0 || bytes[pos - 1].is_ascii_whitespace();
        if boundary_ok {
            let after = &tag[pos + needle.len()..];
            let Some(end) = after.find('"') else {
                return String::new();
            };
            return after[..end]
                .replace("&lt;", "<")
                .replace("&gt;", ">")
                .replace("&quot;", "\"")
                .replace("&amp;", "&");
        }
        search_from = pos + needle.len();
    }
    String::new()
}

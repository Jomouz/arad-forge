// SPDX-License-Identifier: GPL-3.0-only
//! Small, read-only snapshots shared by the editor and the visual workbench.
use super::{
    Atom, GameIndex, Icon, Outfit, PlacementKind, Reference, ReferenceKind, Script, Section,
    image_ref, name,
};
use crate::core::{
    archive::{DecompileMode, Rendered, Source},
    media::parse_ani,
    script::paths::resolve_ref,
};

#[derive(Clone, Debug, Default)]
pub struct EquipmentSet {
    pub name: Option<String>,
    pub master: Option<i32>,
    pub members: Vec<i32>,
    pub bonuses: Vec<String>,
    pub formatted_bonuses: Vec<(String, Vec<String>)>,
    pub truncated: bool,
}

fn is_bonus(section: &Section) -> bool {
    matches!(section.name.as_str(), "piece set ability" | "set ability")
}

// An effect inside [if] inside [piece set ability] is not a base stat,
// even when the innermost parent isn't the bonus block itself.
pub(super) fn base_fields(script: &Script) -> impl Iterator<Item = &Section> {
    let mut skip_until = 0;
    let mut legacy_bonus = false;
    let mut unclosed_enchant = false;
    script.sections.iter().filter(move |section| {
        if section.tag < skip_until {
            return false;
        }
        if matches!(section.name.as_str(), "enchant" | "enchant table") {
            if let Some(end) = section.close {
                skip_until = end;
            } else {
                unclosed_enchant = true;
            }
            return false;
        }
        if unclosed_enchant {
            if matches!(
                section.name.as_str(),
                "avatar emblem target type" | "avatar jewel target type"
            ) {
                unclosed_enchant = false;
            } else {
                return false;
            }
        }
        if is_bonus(section) {
            if let Some(end) = section.close {
                skip_until = end;
            } else {
                legacy_bonus = true;
            }
            return false;
        }
        if section.name == "set item master" {
            legacy_bonus = false;
        }
        if matches!(section.name.as_str(), "if" | "then" | "condition" | "pvp")
            && let Some(end) = section.close
        {
            skip_until = end;
            if section.name == "pvp" {
                return false;
            }
        }
        !legacy_bonus
    })
}

impl EquipmentSet {
    pub(super) fn read(script: &Script) -> Option<Self> {
        let master = script
            .field("set item master")
            .first()
            .and_then(Atom::int)
            .filter(|id| *id > 0);
        let members = script.field("set item");
        let title = script.string("set name");
        if master.is_none() && members.is_empty() && title.is_none() {
            return None;
        }
        let mut set = Self {
            name: title.map(str::to_owned),
            master,
            ..Self::default()
        };
        for id in members.iter().filter_map(Atom::int).filter(|id| *id > 0) {
            if !set.members.contains(&id) {
                if set.members.len() == 32 {
                    set.truncated = true;
                    break;
                }
                set.members.push(id);
            }
        }
        // In early text scripts [set item master] terminates [set ability]
        // without an explicit close. Never infer effects past another block.
        for (i, section) in script.sections.iter().enumerate() {
            if !is_bonus(section) {
                continue;
            }
            let next = &script.sections[i + 1..];
            let Some(close) = section.close.or_else(|| {
                let end = next
                    .iter()
                    .find(|s| is_bonus(s) || s.name == "set item master")?;
                (section.name == "set ability" && end.name == "set item master").then_some(end.tag)
            }) else {
                continue;
            };
            let threshold = script
                .data(section)
                .first()
                .and_then(Atom::int)
                .filter(|n| *n > 0);
            let group_label =
                threshold.map_or_else(|| "套装效果".into(), |n| format!("{n} 件套装"));
            let rendered = super::item::format_set_bonus_block(script, section, close);
            if !rendered.is_empty() {
                set.formatted_bonuses.push((group_label, rendered));
            }
            for effect in next.iter().take_while(|s| s.tag < close) {
                // Conditional actions are not unconditional set stats. Keep
                // their nested operands out of this raw summary.
                if set.bonuses.len() == 32 {
                    set.truncated = true;
                    break;
                }
                if matches!(
                    effect.name.as_str(),
                    "if" | "then" | "condition" | "on equip" | "on attack"
                ) {
                    break;
                }
                if effect.close.is_some() {
                    break;
                }
                let data = script.data(effect);
                if data.is_empty() || data.len() > 6 {
                    continue;
                }
                let label = threshold.map_or_else(|| "套装".into(), |n| format!("{n} 件"));
                let values = data.iter().map(Atom::label).collect::<Vec<_>>().join(" ");
                set.bonuses
                    .push(format!("{label} · [{}] {values}", effect.name));
            }
        }
        // Some higher-version sets place `[fullset basic explain]` / `[fullset explain]` at top level.
        for tag in [
            "fullset basic explain",
            "fullset detail explain",
            "fullset explain",
        ] {
            if let Some(sec) = script.first(tag)
                && script.parent(sec).is_none()
                && let Some(raw) = script.data(sec).first().and_then(Atom::text)
            {
                let cleaned = super::item::clean_display_text(raw);
                let lines: Vec<String> = cleaned
                    .lines()
                    .map(str::trim)
                    .filter(|l| !l.is_empty())
                    .map(str::to_owned)
                    .collect();
                if !lines.is_empty() {
                    set.formatted_bonuses.push(("套装说明".into(), lines));
                }
            }
        }
        Some(set)
    }
}

#[derive(Debug)]
pub struct VisualRow {
    pub id: Option<i32>,
    pub name: String,
    pub path: Option<String>,
    pub icon: Option<Icon>,
    pub detail: String,
}

#[derive(Default, Debug)]
pub struct Visual {
    pub title: String,
    pub rows: Vec<VisualRow>,
    pub bonuses: Vec<String>,
    pub formatted_bonuses: Vec<(String, Vec<String>)>,
    pub outfit: Option<Outfit>,
    pub warning: Option<String>,
}

impl Visual {
    pub fn single_avatar(source: &Source, path: &str) -> Self {
        let script = read_small(source, path);
        let clear_warning = script.as_ref().and_then(|s| {
            if (s.first("clear avatar").is_some()
                && s.field("clear avatar").first().and_then(Atom::int) != Some(0))
                || (s.first("random clear avatar").is_some()
                    && s.field("random clear avatar").first().and_then(Atom::int) != Some(0))
            {
                return Some("透明 / 克隆装扮无独立外观图层（游戏内复制所选装扮外观）".into());
            }
            if s.string("equipment type").is_some_and(|t| {
                let lower = t.trim().trim_matches(['[', ']', '`']).to_ascii_lowercase();
                lower == "aurora avatar" || lower == "오라 아바타"
            }) || (s.string("equipment type").is_none()
                && path.to_ascii_lowercase().contains("/aura/"))
            {
                return Some("光环装扮使用特效动画，无静态待机纸娃娃图层".into());
            }
            None
        });
        let outfit = script
            .filter(is_avatar)
            .and_then(|item| Outfit::read(source, &[(path, item)]));
        let warning = outfit
            .is_none()
            .then(|| clear_warning.unwrap_or_else(|| "此脚本没有可确认的待机图层".into()));
        Self {
            title: "单件试穿".into(),
            outfit,
            warning,
            ..Self::default()
        }
    }

    pub fn for_reference(source: &Source, index: &GameIndex, link: &Reference) -> Self {
        let kind = link.kind;
        if matches!(
            kind,
            ReferenceKind::Monster
                | ReferenceKind::QuestMonster
                | ReferenceKind::PassiveObject
                | ReferenceKind::MapNpc
        ) {
            return Self::map_entity(source, index, link);
        }
        if kind == ReferenceKind::Npc {
            return Self::npc(source, index, link.id);
        }
        if kind == ReferenceKind::Master
            && let Some(entry) = index.equipment(link.id)
            && let Some(script) = read_small(source, &entry.path)
            && let Some(set) = EquipmentSet::read(&script)
            && !set.members.is_empty()
        {
            return Self::set_members(source, index, &set, Some(link.id));
        }
        let title = match kind {
            ReferenceKind::Outfit => "时装搭配",
            ReferenceKind::Set => "套装成员",
            ReferenceKind::Equipment => "APC 装备",
            ReferenceKind::QuickItem => "快捷物品",
            ReferenceKind::Master => "套装主件",
            ReferenceKind::QuestDrop => "任务掉落物品",
            ReferenceKind::QuestRequired => "任务所需物品",
            ReferenceKind::QuestReward => "任务奖励物品",
            _ => "商店物品",
        };
        let equipment = matches!(
            kind,
            ReferenceKind::Outfit
                | ReferenceKind::Set
                | ReferenceKind::Equipment
                | ReferenceKind::Master
        );
        Self::items(source, index, title, &link.members, equipment)
    }

    /// Follow only one explicit master link. A stale link or a cycle must never
    /// pull an unrelated set into the current item's details.
    pub fn for_set(source: &Source, index: &GameIndex, path: &str, set: &EquipmentSet) -> Self {
        if !set.members.is_empty() {
            let id = set
                .members
                .iter()
                .find(|&&n| index.equipment(n).is_some_and(|e| e.path == path))
                .copied()
                .or_else(|| index.item_by_path(path).and_then(|e| e.id));
            return Self::set_members(source, index, set, id);
        }
        let Some(id) = set.master else {
            return Self::set_members(source, index, set, None);
        };
        if let Some(entry) = index.equipment(id)
            && entry.path != path
            && let Some(script) = read_small(source, &entry.path)
            && let Some(master) = EquipmentSet::read(&script)
            && master
                .members
                .iter()
                .any(|&n| index.equipment(n).is_some_and(|e| e.path == path))
        {
            return Self::set_members(source, index, &master, Some(id));
        }
        let mut view = Self::items(source, index, "套装主件", &[id], true);
        // The referenced master may itself be a costume. It is not an
        // accurate preview of the selected item when the link is stale.
        view.outfit = Self::single_avatar(source, path).outfit;
        view.warning = Some("未能从主件核对套装成员".into());
        view
    }

    fn set_members(
        source: &Source,
        index: &GameIndex,
        set: &EquipmentSet,
        owner: Option<i32>,
    ) -> Self {
        let mut ids = set.members.clone();
        // Some early editions list only the other pieces, newer editions
        // include the owner (not necessarily at the beginning).
        if let Some(id) = owner
            && !ids.contains(&id)
        {
            ids.insert(0, id);
        }
        let mut view = Self::items(
            source,
            index,
            set.name.as_deref().unwrap_or("套装成员"),
            &ids,
            true,
        );
        if set.truncated {
            view.outfit = None;
            view.warning = Some("套装成员或属性超过 32 项，仅展示部分数据".into());
        }
        view.bonuses.clone_from(&set.bonuses);
        view.formatted_bonuses.clone_from(&set.formatted_bonuses);
        view
    }

    pub fn for_part_set(
        source: &Source,
        index: &GameIndex,
        path: &str,
        part_set_index: i32,
        is_avatar: bool,
    ) -> Self {
        let mut view = Self {
            title: format!("分件套装 #{part_set_index}"),
            ..Self::default()
        };
        if let Some(def) = index.part_sets.get(&part_set_index) {
            if let Some(script) = read_small(source, &def.path)
                && let Some(set) = EquipmentSet::read(&script)
            {
                if let Some(name) = set.name {
                    view.title = name;
                }
                view.bonuses = set.bonuses;
                view.formatted_bonuses = set.formatted_bonuses;
            }
            for slot in &def.slots {
                view.rows.push(VisualRow {
                    id: None,
                    name: slot.name.clone(),
                    path: None,
                    icon: None,
                    detail: super::item::part_label_from_raw(&slot.part),
                });
            }
        } else {
            view.warning = Some(format!(
                "未在 etc/equipmentpartset.etc 中找到分件套装 #{part_set_index}"
            ));
        }
        if is_avatar {
            let single = Self::single_avatar(source, path);
            view.outfit = single.outfit;
            if view.warning.is_none() {
                view.warning = single.warning;
            }
        }
        view
    }

    fn items(
        source: &Source,
        index: &GameIndex,
        title: &str,
        ids: &[i32],
        equipment: bool,
    ) -> Self {
        let mut view = Self {
            title: title.into(),
            ..Self::default()
        };
        let mut parts = Vec::new();
        for &id in ids.iter().take(33) {
            let entry = if equipment {
                index.equipment(id)
            } else {
                index.item(id)
            };
            let script = entry.and_then(|e| read_small(source, &e.path));
            let mut detail = String::new();
            if let Some(script) = &script {
                detail = script
                    .string("equipment type")
                    .or_else(|| script.string("stackable type"))
                    .unwrap_or_default()
                    .to_owned();
                if let Some(level) = script.field("minimum level").first().and_then(Atom::int) {
                    detail.push_str(&format!("  Lv.{level}"));
                }
            }
            view.rows.push(VisualRow {
                id: Some(id),
                name: entry.map_or("未登记", |e| index.item_name(e)).into(),
                path: entry.map(|e| e.path.clone()),
                icon: script.as_ref().and_then(|s| image_ref(s, "icon")),
                detail,
            });
            if let (Some(entry), Some(script)) = (entry, script)
                && is_avatar(&script)
            {
                parts.push((entry.path.as_str(), script));
            }
        }
        if !parts.is_empty() && parts.len() == ids.len() {
            view.outfit = Outfit::read(source, &parts);
            if view.outfit.is_none() {
                view.warning = Some("无法确认共用待机动作，仅显示部件".into());
            }
        }
        view
    }

    fn map_entity(source: &Source, index: &GameIndex, link: &Reference) -> Self {
        let mut view = if link.kind == ReferenceKind::MapNpc {
            Self::npc(source, index, link.id)
        } else {
            Self::default()
        };
        let monster = matches!(
            link.kind,
            ReferenceKind::Monster | ReferenceKind::QuestMonster
        );
        view.title = match link.kind {
            ReferenceKind::Monster => "怪物",
            ReferenceKind::QuestMonster => "任务怪物",
            ReferenceKind::MapNpc => "地图 NPC",
            _ => "被动对象",
        }
        .into();
        let mut detail = String::new();
        if let Some(p) = &link.placement {
            detail = format!("X {}  Y {}", p.x, p.y);
            if let Some(z) = p.z {
                detail.push_str(&format!("  Z {z}"));
            }
            match p.kind {
                PlacementKind::Monster {
                    conditional,
                    mode,
                    rank,
                    level,
                    relative_level,
                    npc,
                    modifiers,
                    ..
                } => {
                    let mode = match mode {
                        "fixed" => "固定",
                        "half" => "半数",
                        _ => "比例",
                    };
                    let rank = match rank {
                        "boss" => "BOSS",
                        "champion" => "精英",
                        "super champion" => "超级精英",
                        _ => "普通",
                    };
                    let prefix = if conditional {
                        "条件怪物"
                    } else {
                        "怪物"
                    };
                    view.title = format!("{mode}{prefix} · {rank}");
                    if relative_level {
                        detail.push_str(&format!("  等级 {level:+}"));
                    } else {
                        detail.push_str(&format!("  Lv.{level}"));
                    }
                    if let Some(id) = npc {
                        detail.push_str(&format!("  NPC {id}"));
                    }
                    if modifiers != 0 {
                        detail.push_str(&format!("  词缀 {modifiers}"));
                    }
                }
                PlacementKind::Special { count } => {
                    view.title = "特殊被动对象".into();
                    detail.push_str(&format!("  事件 {count}"));
                }
                PlacementKind::Npc { right } => {
                    detail.push_str(if right { "  向右" } else { "  向左" });
                    if let Some(row) = view.rows.first_mut() {
                        row.detail = detail;
                    }
                    return view;
                }
                PlacementKind::Passive => {}
            }
        }
        if link.kind == ReferenceKind::MapNpc {
            return view;
        }
        let path = link.target(index);
        let script = path.and_then(|p| read_small(source, p));
        let title = match (path, &script) {
            (Some(p), Some(s)) => entity_name(s, p),
            (Some(p), None) => {
                view.warning = Some("脚本不可读或过大".into());
                super::file_name(p).into()
            }
            _ => "未登记".into(),
        };
        view.rows.push(VisualRow {
            id: Some(link.id),
            name: title,
            path: path.map(str::to_owned),
            icon: script.as_ref().and_then(|s| image_ref(s, "face image")),
            detail,
        });
        if let (Some(path), Some(script)) = (path, script)
            && let Some(ani) = entity_motion(source, path, &script, monster)
        {
            view.rows.push(VisualRow {
                id: None,
                name: if monster {
                    "待机动画"
                } else {
                    "基础动画"
                }
                .into(),
                icon: first_frame(source, &ani),
                detail: ani.clone(),
                path: Some(ani),
            });
        }
        view
    }

    pub fn npc(source: &Source, index: &GameIndex, id: i32) -> Self {
        let mut view = Self {
            title: format!("NPC {id}"),
            ..Self::default()
        };
        let Some(path) = index.npcs.get(&id) else {
            view.warning = Some("NPC 未登记".into());
            return view;
        };
        let Some(script) = read_small(source, path) else {
            view.warning = Some("无法读取 NPC 脚本".into());
            return view;
        };
        let title = name(&script, path, &["name", "field name"]);
        view.rows.push(VisualRow {
            id: Some(id),
            name: title,
            path: Some(path.clone()),
            icon: None,
            detail: script
                .string("field name")
                .filter(|name| !name.trim().to_ascii_lowercase().ends_with(".ani"))
                .unwrap_or_default()
                .to_owned(),
        });
        for (tag, label) in [
            ("small face", "小头像"),
            ("big face", "大头像"),
            ("popup face", "对话头像"),
        ] {
            if let Some(icon) = image_ref(&script, tag) {
                view.rows.push(VisualRow {
                    id: None,
                    name: label.into(),
                    path: None,
                    detail: format!("{} · #{}", icon.path, icon.frame),
                    icon: Some(icon),
                });
            }
        }
        let mut seen = std::collections::HashSet::new();
        let mut motions = Vec::new();
        let (field, other): (Vec<_>, Vec<_>) = script
            .sections
            .iter()
            .partition(|s| s.name == "field animation");
        'sections: for section in field.into_iter().chain(other) {
            for raw in script.atoms[section.direct.clone()]
                .iter()
                .filter_map(Atom::text)
                .filter(|s| s.trim().to_ascii_lowercase().ends_with(".ani"))
            {
                if motions.len() == 32 {
                    view.warning = Some("仅列出前 32 个动画引用".into());
                    break 'sections;
                }
                let ani = resolve_ref(path, raw, |p| source.entry_size(p).is_some());
                if !seen.insert(
                    ani.clone()
                        .unwrap_or_else(|| raw.replace('\\', "/").to_ascii_lowercase()),
                ) {
                    continue;
                }
                let icon = ani.as_deref().and_then(|p| first_frame(source, p));
                motions.push(VisualRow {
                    id: None,
                    name: if section.name == "field animation" {
                        "场景动画".into()
                    } else {
                        format!("[{}]", section.name)
                    },
                    detail: raw.into(),
                    path: ani,
                    icon,
                });
            }
        }
        let count = motions.len();
        for (i, mut row) in motions.into_iter().enumerate() {
            row.name = format!("{} · {}/{}", row.name, i + 1, count);
            if row.path.is_none() {
                row.name.push_str(" · 未找到");
            }
            view.rows.push(row);
        }
        view
    }
}

fn entity_name(script: &Script, path: &str) -> String {
    let label = name(script, path, &["name", "map name"]);
    if label.contains("???")
        || label.contains('\u{fffd}')
        || label.starts_with("未找到字符串")
        || label.starts_with('<') && label.contains("::")
    {
        super::file_name(path).into()
    } else {
        label
    }
}

#[cfg(feature = "gui")]
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug, Default)]
pub(crate) enum MapLayer {
    DistantBack,
    MiddleBack,
    CloseBack,
    Bottom,
    #[default]
    Normal,
    Close,
    Cover,
}

#[cfg(feature = "gui")]
impl MapLayer {
    pub(crate) fn from_tag(tag: &str) -> Self {
        match tag.to_ascii_lowercase().as_str() {
            "[distantback]" => Self::DistantBack,
            "[middleback]" => Self::MiddleBack,
            "[closeback]" => Self::CloseBack,
            "[bottom]" => Self::Bottom,
            "[close]" => Self::Close,
            "[cover]" => Self::Cover,
            _ => Self::Normal,
        }
    }
}

#[cfg(feature = "gui")]
pub(crate) struct MapAppearance {
    pub name: String,
    pub layer: MapLayer,
    pub repeat: Option<i32>,
    pub animation: Option<crate::core::media::AniData>,
}

#[cfg(feature = "gui")]
impl MapAppearance {
    pub fn read(source: &Source, path: &str, monster: bool) -> Option<Self> {
        let script = read_small(source, path)?;
        let layer = MapLayer::from_tag(script.string("layer").unwrap_or_default());
        // Scrolling scenery uses [horizontal interval, vertical travel]. Other
        // object types use [int data] for completely unrelated parameters.
        let repeat = match script.field("int data") {
            [step, travel] if !monster && layer < MapLayer::Bottom && travel.int().is_some() => {
                step.int().filter(|n| (32..=4096).contains(n))
            }
            _ => None,
        };
        let animation = entity_motion(source, path, &script, monster)
            .and_then(|ani| read_animation(source, &ani));
        Some(Self {
            name: entity_name(&script, path),
            layer,
            repeat,
            animation,
        })
    }

    /// Only read the alternate ACT/ANI after the idle failed to yield pixels.
    pub fn movement(source: &Source, path: &str) -> Option<crate::core::media::AniData> {
        let script = read_small(source, path)?;
        let ani = resolve_motion(source, path, &script, ["move action", "move motion"])?;
        read_animation(source, &ani)
    }
}

fn entity_motion(source: &Source, path: &str, script: &Script, monster: bool) -> Option<String> {
    let tags = if monster {
        ["waiting action", "waiting motion"]
    } else {
        ["basic action", "basic motion"]
    };
    resolve_motion(source, path, script, tags)
}

fn resolve_motion(source: &Source, path: &str, script: &Script, tags: [&str; 2]) -> Option<String> {
    let resolve =
        |base: &str, raw: &str| resolve_ref(base, raw, |p| source.entry_size(p).is_some());
    tags.into_iter().find_map(|tag| {
        let target = resolve(path, script.string(tag)?)?;
        if target.ends_with(".ani") {
            return Some(target);
        }
        if !target.ends_with(".act") {
            return None;
        }
        let action = read_small(source, &target)?;
        let motion = action.first("motion")?;
        let base = action.nested(motion, "base ani").next()?;
        let raw = action.data(base).first()?.text()?;
        resolve(&target, raw).filter(|p| p.ends_with(".ani"))
    })
}

pub(super) fn is_avatar(script: &Script) -> bool {
    script.string("equipment type").is_some_and(|kind| {
        let cleaned = kind
            .trim()
            .trim_matches(['[', ']', '`'])
            .to_ascii_lowercase();
        cleaned.ends_with(" avatar") || cleaned.ends_with("아바타")
    }) && script.first("variation").is_some()
}

pub(super) fn read_small(source: &Source, path: &str) -> Option<Script> {
    (source.entry_size(path)? <= 512 * 1024).then(|| Script::read(source, path))?
}

pub(crate) fn read_animation(source: &Source, path: &str) -> Option<crate::core::media::AniData> {
    if source.entry_size(path)? > 1024 * 1024 {
        return None;
    }
    let bytes = source.read_file(path);
    let text = if matches!(source, Source::Nkpi(_) | Source::Protected(_))
        || source.is_script_bytes(&bytes)
    {
        match source.render_bytes(path, &bytes, DecompileMode::Structured, false) {
            Rendered::Script { text, .. } | Rendered::Text { text, .. } => Some(text),
            _ => None,
        }
    } else {
        None
    };
    parse_ani(&bytes, text.as_deref())
}

pub(super) fn first_frame(source: &Source, path: &str) -> Option<Icon> {
    let frame = read_animation(source, path)?
        .frames
        .into_iter()
        .find(|f| !f.image_path.is_empty())?;
    Some(Icon {
        path: frame.image_path,
        frame: frame.frame_index,
    })
}

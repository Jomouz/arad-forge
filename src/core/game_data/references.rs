// SPDX-License-Identifier: GPL-3.0-only
//! Numeric links are script operands, not a global search for matching integers.
use crate::core::script::{
    structure::Section,
    syntax::{TokenKind, tokenize_line},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReferenceKind {
    Outfit,
    Equipment,
    Set,
    Master,
    Item,
    QuickItem,
    Npc,
    MapNpc,
    PassiveObject,
    Monster,
    QuestMonster,
    QuestDrop,
    QuestRequired,
    QuestReward,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reference {
    pub kind: ReferenceKind,
    pub id: i32,
    pub members: Vec<i32>,
    pub placement: Option<super::MapPlacement>,
}

impl Reference {
    pub fn single(kind: ReferenceKind, id: i32) -> Self {
        Self {
            kind,
            id,
            members: vec![id],
            placement: None,
        }
    }

    pub fn target<'a>(&self, index: &'a super::GameIndex) -> Option<&'a str> {
        match self.kind {
            ReferenceKind::Npc | ReferenceKind::MapNpc => {
                index.npcs.get(&self.id).map(String::as_str)
            }
            ReferenceKind::Monster | ReferenceKind::QuestMonster => {
                index.monsters.get(&self.id).map(String::as_str)
            }
            ReferenceKind::PassiveObject => index.passive_objects.get(&self.id).map(String::as_str),
            ReferenceKind::Item
            | ReferenceKind::QuickItem
            | ReferenceKind::QuestDrop
            | ReferenceKind::QuestRequired
            | ReferenceKind::QuestReward => Some(&index.item(self.id)?.path),
            _ => Some(&index.equipment(self.id)?.path),
        }
    }

    pub fn accepts(&self, path: &str) -> bool {
        Self::kinds_for_path(path).contains(&self.kind)
    }

    pub fn kinds_for_path(path: &str) -> &'static [ReferenceKind] {
        use ReferenceKind::*;
        match path.rsplit_once('.').map(|(_, ext)| ext) {
            Some("etc") => &[Outfit],
            Some("aic") => &[Outfit, Equipment, QuickItem],
            Some("equ") => &[Set, Master],
            Some("shp") if !path.starts_with("cashshop/") => &[Npc, Item],
            Some("map") => &[PassiveObject, Monster, MapNpc],
            Some("qst") => &[Npc, QuestMonster, QuestDrop, QuestRequired, QuestReward],
            _ => &[],
        }
    }

    /// Use the current buffer, including unsaved edits. Bound work on a pointer
    /// move and refuse an ambiguous record instead of guessing a column.
    pub fn at(lines: &[String], sections: &[Section], line: usize, col: usize) -> Option<Self> {
        let end = sections.partition_point(|s| (s.line, s.col.end) <= (line, col));
        let section = sections.get(end.checked_sub(1)?)?;
        if line > section.end_line {
            return None;
        }
        let kind = match super::quest::tag(&section.norm) {
            "avatar" => ReferenceKind::Outfit,
            "equipment" => ReferenceKind::Equipment,
            "set item" => ReferenceKind::Set,
            "set item master" => ReferenceKind::Master,
            "quick item" => ReferenceKind::QuickItem,
            "passive object" | "special passive object" | "monster" | "monster condition" => {
                return super::map::reference_at(lines, section, line, col);
            }
            "npc" => {
                if let Some(link) = super::map::reference_at(lines, section, line, col) {
                    return Some(link);
                }
                ReferenceKind::Npc
            }
            "item list" | "sell item" | "판매 아이템" | "one a day item" => {
                ReferenceKind::Item
            }
            "index"
                if sections[..end - 1].iter().rev().any(|s| {
                    s.line <= line
                        && line <= s.end_line
                        && super::quest::tag(&s.norm) == "sell item list"
                }) =>
            {
                ReferenceKind::Item
            }
            "npc index" | "complete npc index" | "delete npc index" => ReferenceKind::Npc,
            "depend give item" => ReferenceKind::QuestReward,
            "monster reward item" | "enemy reward item" | "clear reward item" => {
                ReferenceKind::QuestDrop
            }
            "int data" => match quest_type(lines, sections, end - 1, "type")?.as_str() {
                "seeking" => ReferenceKind::QuestRequired,
                "hunt monster" | "hunt enemy" => ReferenceKind::QuestMonster,
                "meet npc" => ReferenceKind::Npc,
                _ => return None,
            },
            "reward selection int data"
                if quest_type(lines, sections, end - 1, "reward type").as_deref()
                    != Some("event creature evolution") =>
            {
                ReferenceKind::QuestReward
            }
            "reward int data"
                if matches!(
                    quest_type(lines, sections, end - 1, "reward type").as_deref(),
                    Some("item" | "title" | "circle dungeon")
                ) || !sections
                    .iter()
                    .any(|s| super::quest::tag(&s.norm) == "reward type") =>
            {
                ReferenceKind::QuestReward
            }
            _ => return None,
        };
        // The shop's fixed and tabbed lists are flat; even a long list needs
        // only the hovered integer, not a copy of every cell.
        if kind == ReferenceKind::Item {
            let text = lines.get(line)?;
            if text.len() > 16 * 1024 {
                return None;
            }
            let (tokens, _) = tokenize_line(text, false);
            let token = tokens
                .iter()
                .find(|t| t.range.start == col && t.kind == TokenKind::Number)?;
            if section
                .close
                .as_ref()
                .is_some_and(|(n, r)| (line, col) >= (*n, r.start))
                || !super::script::whole_number(text, &token.range)
            {
                return None;
            }
            let id = text[token.range.clone()].parse().ok()?;
            return (id > 0).then(|| Self::single(kind, id));
        }
        if section.end_line.checked_sub(section.line)? > 256 {
            return None;
        }
        let mut values = Vec::new();
        let mut job_markers = Vec::new();
        let mut picked = None;
        let mut bytes = 0;
        'body: for (i, text) in lines
            .get(section.line..=section.end_line)?
            .iter()
            .enumerate()
        {
            bytes += text.len();
            if bytes > 16384 {
                return None;
            }
            let start = if i == 0 { section.col.end } else { 0 };
            let text = text.get(start..)?;
            let (tokens, open) = tokenize_line(text, false);
            if open {
                return None;
            }
            for t in tokens {
                let raw = &text[t.range.clone()];
                match t.kind {
                    TokenKind::CloseTag | TokenKind::Tag => break 'body,
                    TokenKind::Comment => break,
                    TokenKind::Text if raw.trim().is_empty() => continue,
                    TokenKind::Str if kind == ReferenceKind::Outfit && values.len() % 2 == 0 => {
                        let slot = raw.strip_prefix("`[")?.strip_suffix("]`")?;
                        if !slot.to_ascii_lowercase().ends_with(" avatar")
                            && !slot.ends_with("아바타")
                        {
                            return None;
                        }
                        values.push(0);
                    }
                    TokenKind::Str
                        if matches!(
                            super::quest::tag(&section.norm),
                            "reward int data" | "reward selection int data"
                        ) && (raw.eq_ignore_ascii_case("`[job]`")
                            || raw == "`[직업]`"
                            || raw == "`직업`") =>
                    {
                        job_markers.push(values.len());
                        values.push(0);
                    }
                    TokenKind::Number => {
                        if !super::script::whole_number(text, &t.range) {
                            return None;
                        }
                        if kind == ReferenceKind::Outfit && values.len() % 2 == 0 {
                            return None;
                        }
                        if line == section.line + i && col == start + t.range.start {
                            picked = Some(values.len());
                        }
                        values.push(raw.parse::<i32>().ok()?);
                    }
                    _ => return None,
                }
            }
        }
        let picked = picked?;
        if matches!(
            kind,
            ReferenceKind::QuestDrop
                | ReferenceKind::QuestRequired
                | ReferenceKind::QuestReward
                | ReferenceKind::QuestMonster
        ) {
            return quest_operand(
                kind,
                section,
                lines,
                sections,
                end - 1,
                &values,
                picked,
                &job_markers,
            );
        }
        if kind == ReferenceKind::Npc
            && super::quest::tag(&section.norm) == "int data"
            && matches!(values.len(), 1 | 2)
        {
            if picked != 0 {
                return None;
            }
            let id = values[0];
            return (id >= 0).then(|| Self::single(ReferenceKind::Npc, id));
        }
        let (stride, offset) = match kind {
            ReferenceKind::Equipment => (3, 0),
            ReferenceKind::QuickItem => (2, 0),
            ReferenceKind::Outfit => (2, 1),
            ReferenceKind::Npc | ReferenceKind::Master if values.len() != 1 => return None,
            _ => (1, 0),
        };
        if picked % stride != offset
            || !values.len().is_multiple_of(stride)
            || values.len() / stride > 32
        {
            return None;
        }
        // A few legacy exports contain placeholder triples with another
        // item ID in the quality column. They do not encode normal gear.
        if kind == ReferenceKind::Equipment && values.as_chunks::<3>().0.iter().any(|v| v[1] > 100)
        {
            return None;
        }
        let id = values[picked];
        if id <= 0 && !(kind == ReferenceKind::Npc && id == 0) {
            return None;
        }
        let members = values
            .into_iter()
            .skip(offset)
            .step_by(stride)
            .filter(|n| *n > 0)
            .collect();
        Some(Self {
            kind,
            id,
            members,
            placement: None,
        })
    }
}

// Quest records may wrap across lines or share a line. Only the pointed-to
// operand belongs in the preview, not every item in the section.
#[allow(clippy::too_many_arguments)]
fn quest_operand(
    kind: ReferenceKind,
    section: &Section,
    lines: &[String],
    sections: &[Section],
    section_index: usize,
    values: &[i32],
    picked: usize,
    jobs: &[usize],
) -> Option<Reference> {
    use ReferenceKind::*;
    let id = values[picked];
    if id <= 0 {
        return None;
    }
    let norm = super::quest::tag(&section.norm);
    if kind == QuestReward && !jobs.is_empty() {
        // Mixed stream of 2-int `(id, count)` and 5-token `(id, [job], job, grow, count)`.
        let mut i = 0usize;
        let mut matched = false;
        while i < values.len() {
            if jobs.contains(&(i + 1)) {
                if i + 5 > values.len() {
                    return None;
                }
                if picked == i {
                    matched = true;
                }
                i += 5;
            } else {
                if i + 2 > values.len() {
                    return None;
                }
                if picked == i {
                    matched = true;
                }
                i += 2;
            }
        }
        return matched.then(|| Reference::single(kind, id));
    }
    let (stride, kind) = match kind {
        QuestDrop if norm == "clear reward item" => {
            if picked % 6 != 2 {
                return None;
            }
            (6, QuestDrop)
        }
        QuestDrop => {
            let enemy = norm == "enemy reward item";
            let stride = if enemy { 8 } else { 7 };
            match picked % stride {
                0 if !enemy => (stride, QuestMonster),
                0 => match values.get(picked + 1) {
                    Some(&1) => (stride, QuestMonster),
                    Some(&3) => (stride, PassiveObject),
                    _ => return None,
                },
                n if n == stride - 4 => (stride, QuestDrop),
                _ => return None,
            }
        }
        QuestMonster => {
            let hunt_enemy =
                quest_type(lines, sections, section_index, "type").as_deref() == Some("hunt enemy");
            if hunt_enemy {
                if picked % 5 != 2 {
                    return None;
                }
                match values.get(picked + 1) {
                    Some(&1) => (5, QuestMonster),
                    Some(&3) => (5, PassiveObject),
                    _ => return None,
                }
            } else if picked % 4 == 2 {
                (4, kind)
            } else {
                return None;
            }
        }
        QuestRequired | QuestReward if picked.is_multiple_of(2) => (2, kind),
        _ => return None,
    };
    values
        .len()
        .is_multiple_of(stride)
        .then(|| Reference::single(kind, id))
}

// `[sub type]` and comments can separate the discriminator from its data.
fn quest_type(lines: &[String], sections: &[Section], index: usize, tag: &str) -> Option<String> {
    let data = &sections[index];
    let read_section = |field: &Section| -> Option<String> {
        if field.end_line.checked_sub(field.line)? > 16 {
            return None;
        }
        let mut result = None;
        for (i, text) in lines.get(field.line..=field.end_line)?.iter().enumerate() {
            if text.len() > 4096 {
                return None;
            }
            let text = text.get(if i == 0 { field.col.end } else { 0 }..)?;
            for token in tokenize_line(text, false).0 {
                let raw = &text[token.range];
                match token.kind {
                    TokenKind::Comment => break,
                    TokenKind::Text if raw.trim().is_empty() => continue,
                    TokenKind::Str if result.is_none() => {
                        let value = raw.strip_prefix('`')?.strip_suffix('`')?;
                        result = Some(super::quest::discriminator(value));
                    }
                    TokenKind::CloseTag => return result,
                    _ => return None,
                }
            }
        }
        result
    };
    if let Some(field) = sections[..index]
        .iter()
        .rev()
        .take(64)
        .find(|s| s.depth <= data.depth && super::quest::tag(&s.norm) == tag)
    {
        return (field.depth == data.depth)
            .then(|| read_section(field))
            .flatten();
    }
    if sections.len() > 256 {
        return None;
    }
    let mut found: Option<String> = None;
    for field in sections
        .iter()
        .filter(|s| super::quest::tag(&s.norm) == tag)
    {
        let value = read_section(field)?;
        if let Some(prev) = &found {
            if prev != &value {
                return None;
            }
        } else {
            found = Some(value);
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::{Reference, ReferenceKind};
    use crate::core::script::structure::analyze;
    use crate::core::script::syntax::line_string_states;

    #[test]
    fn shop_110_sell_item_list_index_resolves_as_item_reference() {
        let lines: Vec<String> = [
            "#PVF_File",
            "[sell item list]",
            "\t[item]",
            "\t\t[index]",
            "\t\t\t100301703",
            "\t[/item]",
            "[/sell item list]",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect();
        let states = line_string_states(&lines);
        let structure = analyze(&lines, &states);
        let col = lines[4].find("100301703").unwrap();
        let found = Reference::at(&lines, &structure.sections, 4, col);
        assert_eq!(
            found.map(|r| (r.kind, r.id)),
            Some((ReferenceKind::Item, 100301703))
        );
    }
}

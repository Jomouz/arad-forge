// SPDX-License-Identifier: GPL-3.0-only
//! Map operands form a stream: neither a newline nor an enum starts a record.
use super::{Reference, ReferenceKind, script::whole_number};
use crate::core::script::{
    structure::Section,
    syntax::{TokenKind, tokenize_line},
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MapPlacement {
    pub id: i32,
    pub line: usize,
    pub col: usize,
    pub x: i32,
    pub y: i32,
    pub z: Option<i32>,
    pub kind: PlacementKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlacementKind {
    Passive,
    Special {
        count: usize,
    },
    Npc {
        right: bool,
    },
    Monster {
        conditional: bool,
        relative_level: bool,
        level: i32,
        random_drops: i32,
        specified_drops: i32,
        mode: &'static str,
        rank: &'static str,
        npc: Option<i32>,
        modifiers: usize,
    },
}

#[derive(Clone, Copy)]
enum Operand<'a> {
    Int(i32),
    Label(&'a str),
}

struct Stream<'a> {
    values: Vec<(usize, usize, Operand<'a>)>,
    pos: usize,
}

impl<'a> Stream<'a> {
    fn read(lines: &'a [String], section: &Section) -> Option<Self> {
        let mut values = Vec::new();
        let mut remaining = 64 * 1024usize;
        if section.end_line.checked_sub(section.line)? > 1024 {
            return None;
        }
        'body: for (i, text) in lines
            .get(section.line..=section.end_line)?
            .iter()
            .enumerate()
        {
            remaining = remaining.checked_sub(text.len())?;
            let start = if i == 0 { section.col.end } else { 0 };
            let text = text.get(start..)?;
            let (tokens, _) = tokenize_line(text, false);
            for token in tokens {
                let raw = &text[token.range.clone()];
                let value = match token.kind {
                    TokenKind::Tag | TokenKind::CloseTag => break 'body,
                    TokenKind::Comment => break,
                    TokenKind::Text if raw.trim().is_empty() => continue,
                    TokenKind::Number if whole_number(text, &token.range) => {
                        Operand::Int(raw.parse().ok()?)
                    }
                    TokenKind::Str => Operand::Label(raw.strip_prefix("`[")?.strip_suffix("]`")?),
                    _ => return None,
                };
                values.push((section.line + i, start + token.range.start, value));
            }
        }
        Some(Self { values, pos: 0 })
    }

    fn int(&mut self) -> Option<i32> {
        let Operand::Int(n) = self.values.get(self.pos)?.2 else {
            return None;
        };
        self.pos += 1;
        Some(n)
    }

    fn label(&mut self) -> Option<&'a str> {
        let Operand::Label(s) = self.values.get(self.pos)?.2 else {
            return None;
        };
        self.pos += 1;
        Some(s)
    }

    fn consume(&mut self, label: &str) -> bool {
        if matches!(self.values.get(self.pos), Some((_,_,Operand::Label(s))) if s.eq_ignore_ascii_case(label))
        {
            self.pos += 1;
            return true;
        }
        false
    }

    fn party_body(&mut self) -> Option<()> {
        while !self.consume("/hellparty") {
            for _ in 0..3 {
                self.int()?;
            }
        }
        Some(())
    }

    fn special(&mut self) -> Option<PlacementKind> {
        let count = usize::try_from(self.int()?).ok()?;
        for _ in 0..count {
            if self.consume("hellparty") {
                self.party_body()?;
            } else {
                let tag = self.label()?;
                if !["trap", "monster", "item", "quest"]
                    .iter()
                    .any(|k| tag.eq_ignore_ascii_case(k))
                {
                    return None;
                }
                for _ in 0..5 {
                    self.int()?;
                }
            }
        }
        Some(PlacementKind::Special { count })
    }

    fn record(&mut self, tag: &str, npc_z: bool) -> Option<MapPlacement> {
        let &(line, col, _) = self.values.get(self.pos)?;
        let id = self.int()?;
        let npc = tag == "npc";
        if npc {
            if self.consume("visible on dungeon if quest clear") {
                self.int()?;
            }
            let _ = self.consume("visible on dungeon clear");
        }
        let right = npc && self.consume("right");
        if npc && !right && !self.consume("left") {
            return None;
        }
        let monster = matches!(tag, "monster" | "monster condition");
        let level = if monster {
            Some((self.int()? != 0, self.int()?))
        } else {
            None
        };
        let x = self.int()?;
        let y = self.int()?;
        let z = if npc && !npc_z {
            None
        } else {
            Some(self.int()?)
        };
        let kind = if let Some((relative_level, level)) = level {
            let random_drops = self.int()?;
            let specified_drops = self.int()?;
            let mode = ["fixed", "half", "ratio"]
                .into_iter()
                .find(|s| self.consume(s))?;
            let npc = if self.consume("npc") {
                Some(self.int()?)
            } else {
                None
            };
            while ["cinematic", "dummy", "displayhuntdummy"]
                .iter()
                .any(|flag| self.consume(flag))
            {}
            let rank = ["normal", "boss", "champion", "super champion"]
                .into_iter()
                .find(|s| self.consume(s))?;
            let mut modifiers = 0;
            if rank.ends_with("champion") {
                modifiers = usize::try_from(self.int()?).ok()?;
                for _ in 0..modifiers {
                    self.label()?;
                }
            }
            if tag == "monster condition" {
                let is_mode = |idx: usize| {
                    matches!(
                        self.values.get(idx),
                        Some((_, _, Operand::Label(s)))
                            if ["fixed", "half", "ratio"]
                                .iter()
                                .any(|m| s.eq_ignore_ascii_case(m))
                    )
                };
                let has_trailing_3 = self.pos + 3 <= self.values.len()
                    && (0..3).all(|k| {
                        matches!(self.values.get(self.pos + k), Some((_, _, Operand::Int(_))))
                    })
                    && (self.pos + 3 == self.values.len() || is_mode(self.pos + 11))
                    && !is_mode(self.pos + 8);
                if has_trailing_3 {
                    for _ in 0..3 {
                        self.int()?;
                    }
                }
            }
            PlacementKind::Monster {
                conditional: tag == "monster condition",
                relative_level,
                level,
                random_drops,
                specified_drops,
                mode,
                rank,
                npc,
                modifiers,
            }
        } else {
            match tag {
                "passive object" => PlacementKind::Passive,
                "special passive object" => self.special()?,
                "npc" => PlacementKind::Npc { right },
                _ => return None,
            }
        };
        Some(MapPlacement {
            id,
            line,
            col,
            x,
            y,
            z,
            kind,
        })
    }
}

impl MapPlacement {
    /// Validate the whole section before exposing any links. Some early NPC
    /// tables omit Z; only switch layouts if the entire table matches.
    pub fn parse(lines: &[String], section: &Section) -> Option<Vec<Self>> {
        let tag = section.norm.as_str();
        let mut stream = Stream::read(lines, section)?;
        let has_npc_visibility = tag == "npc"
            && stream.values.iter().any(|(_, _, op)| {
                matches!(
                    op,
                    Operand::Label(s)
                        if s.eq_ignore_ascii_case("visible on dungeon if quest clear")
                            || s.eq_ignore_ascii_case("visible on dungeon clear")
                )
            });
        // In XY tables the second facing label is operand 5 (zero based).
        let npc_z = tag != "npc"
            || has_npc_visibility
            || (stream.values.len() != 4
                && !matches!(stream.values.get(5), Some((_, _, Operand::Label(_)))));
        let mut records = Vec::new();
        while stream.pos < stream.values.len() {
            records.push(stream.record(tag, npc_z)?);
            // A standalone party table can also follow the final counted event.
            if tag == "special passive object" && stream.consume("hellparty") {
                stream.party_body()?;
                if stream.pos != stream.values.len() {
                    return None;
                }
            }
        }
        Some(records)
    }

    pub fn reference(self) -> Option<Reference> {
        if self.id < 0 {
            return None;
        }
        let kind = match self.kind {
            PlacementKind::Passive | PlacementKind::Special { .. } => ReferenceKind::PassiveObject,
            PlacementKind::Monster { .. } => ReferenceKind::Monster,
            PlacementKind::Npc { .. } => ReferenceKind::MapNpc,
        };
        let mut link = Reference::single(kind, self.id);
        link.placement = Some(self);
        Some(link)
    }
}

pub(super) fn reference_at(
    lines: &[String],
    section: &Section,
    line: usize,
    col: usize,
) -> Option<Reference> {
    MapPlacement::parse(lines, section)?
        .into_iter()
        .find(|p| (p.line, p.col) == (line, col))?
        .reference()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::script::{structure::analyze, syntax::line_string_states};

    fn parse_section(text: &str) -> Vec<MapPlacement> {
        let lines: Vec<String> = text.lines().map(str::to_owned).collect();
        let states = line_string_states(&lines);
        let doc = analyze(&lines, &states);
        MapPlacement::parse(&lines, &doc.sections[0]).expect("parse map section")
    }

    #[test]
    fn parses_110_monster_flags_monster_condition_and_npc_visibility() {
        let monsters = parse_section(
            "[monster]\n\
             1001 1 110 300 200 0 0 0 `[fixed]` `[cinematic]` `[normal]`\n\
             1002 1 110 400 250 0 0 0 `[ratio]` `[NPC]` 55 `[dummy]` `[displayhuntdummy]` `[boss]`\n\
             [/monster]\n",
        );
        assert_eq!(monsters.len(), 2);
        assert_eq!(monsters[0].id, 1001);
        assert_eq!(monsters[1].id, 1002);

        let cond_110 = parse_section(
            "[monster condition]\n\
             2001 1 110 100 200 0 0 0 `[fixed]` `[normal]` 1 2 3\n\
             2002 1 110 300 400 0 0 0 `[half]` `[boss]` 4 5 6\n\
             [/monster condition]\n",
        );
        assert_eq!(cond_110.len(), 2);
        assert_eq!(cond_110[0].id, 2001);
        assert_eq!(cond_110[1].id, 2002);

        let cond_classic = parse_section(
            "[monster condition]\n\
             2001 1 60 100 200 0 0 0 `[fixed]` `[normal]`\n\
             2002 1 60 300 400 0 0 0 `[half]` `[boss]`\n\
             [/monster condition]\n",
        );
        assert_eq!(cond_classic.len(), 2);

        let npcs = parse_section(
            "[NPC]\n\
             301 `[visible on dungeon if quest clear]` 9001 `[right]` 100 200 0\n\
             302 `[visible on dungeon clear]` `[left]` 150 250 0\n\
             [/NPC]\n",
        );
        assert_eq!(npcs.len(), 2);
        assert_eq!(npcs[0].id, 301);
        assert_eq!(npcs[0].z, Some(0));
        assert_eq!(npcs[1].id, 302);
        assert_eq!(npcs[1].z, Some(0));
    }
}

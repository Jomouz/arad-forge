// SPDX-License-Identifier: GPL-3.0-only
use std::{collections::HashMap, ops::Range};

pub(super) use crate::core::script::syntax::whole_number;
use crate::core::{
    archive::{DecompileMode, Rendered, Source, classic::compiler::format_float},
    script::syntax::{TokenKind, tokenize_line},
};

#[derive(Debug)]
pub(super) enum Value {
    Tag(String),
    Text(String),
    Int(i32),
    Float(f32),
    Other,
}

#[derive(Debug)]
pub(super) struct Atom {
    pub value: Value,
    pub span: Range<usize>,
}

impl Atom {
    pub fn int(&self) -> Option<i32> {
        match self.value {
            Value::Int(n) => Some(n),
            _ => None,
        }
    }

    pub fn float(&self) -> Option<f32> {
        match self.value {
            Value::Float(n) if n.is_finite() => Some(n),
            Value::Int(n) => Some(n as f32),
            _ => None,
        }
    }

    pub fn text(&self) -> Option<&str> {
        match &self.value {
            Value::Text(s) => Some(s),
            _ => None,
        }
    }

    pub fn label(&self) -> String {
        match &self.value {
            Value::Text(s) | Value::Tag(s) => s.clone(),
            Value::Int(n) => n.to_string(),
            Value::Float(n) => format_float(*n),
            Value::Other => "未知数据".into(),
        }
    }
}

#[derive(Debug)]
pub(super) struct Section {
    pub name: String,
    pub tag: usize,
    pub direct: Range<usize>,
    pub close: Option<usize>,
}

pub(super) struct Script {
    pub atoms: Vec<Atom>,
    pub sections: Vec<Section>,
    pub text: Option<String>,
    pub partial_tail: bool,
}

impl Script {
    pub fn read(source: &Source, path: &str) -> Option<Self> {
        Self::parse(source, path, &source.read_file(path))
    }

    pub fn parse(source: &Source, path: &str, raw: &[u8]) -> Option<Self> {
        Self::parse_with_type(source, path, raw, None)
    }

    pub fn parse_with_type(
        source: &Source,
        path: &str,
        raw: &[u8],
        known_nkpi_type: Option<i32>,
    ) -> Option<Self> {
        if raw.is_empty() {
            return None;
        }

        let nkpi_type = known_nkpi_type.or_else(|| match source {
            Source::Nkpi(pack) => pack.find(path).map(|entry| entry.data_type),
            Source::Protected(pack) => pack.find(path).map(|rec| rec.data_type as i32),
            _ => None,
        });
        if matches!(source, Source::Nkpi(_) | Source::Protected(_))
            && matches!(nkpi_type, Some(2 | 4))
        {
            return None;
        }
        let has_magic = raw.starts_with(&[0xb0, 0xd0]);
        let item = path.ends_with(".equ") || path.ends_with(".stk");
        let mut text = None;
        let mut partial_tail = false;
        let atoms = match source {
            Source::Classic(pack) if has_magic => {
                let mut atoms = Vec::new();
                let mut link_group = None;
                let mut offset = 2;
                while let Some(token) = raw.get(offset..offset + 5) {
                    if token.starts_with(&[11, 7]) && offset + 6 <= raw.len() {
                        atoms.push(Atom {
                            value: Value::Other,
                            span: offset..offset + 6,
                        });
                        offset += 6;
                        continue;
                    }
                    let n = i32::from_le_bytes(token[1..].try_into().ok()?);
                    let value = match token[0] {
                        2 => Value::Int(n),
                        4 => Value::Float(f32::from_bits(n as u32)),
                        5 => Value::Tag(pack.strtable.get(n)),
                        6..=8 => Value::Text(pack.strtable.get(n)),
                        9 if raw.get(offset + 5) == Some(&10) => {
                            link_group = Some(n);
                            offset += 5;
                            continue;
                        }
                        10 => {
                            let key = pack.strtable.get(n);
                            Value::Text(link_group.take().map_or(key.clone(), |group| {
                                pack.strview.get_str_text(group, &key).replace("\\n", "\n")
                            }))
                        }
                        _ => Value::Other,
                    };
                    atoms.push(Atom {
                        value,
                        span: offset + 1..offset + 5,
                    });
                    offset += 5;
                }
                if offset != raw.len() {
                    // Some classic item directories report the aligned block
                    // size, including 1–3 non-token bytes (not always zero).
                    // This can also look like truncation. Keep the original
                    // bytes and never allow visual edits through this result.
                    if !item
                        || !raw.len().is_multiple_of(4)
                        || raw.len() - offset > 3
                        || !matches!(atoms.first().map(|a| &a.value), Some(Value::Tag(_)))
                        || atoms.len() < 2
                        || atoms
                            .iter()
                            .any(|a| matches!(a.value, Value::Other) && a.span.len() != 6)
                    {
                        return None;
                    }
                    partial_tail = true;
                }
                atoms
            }
            Source::Nkpi(pack) if nkpi_type == Some(1) => nkpi_atoms(
                raw,
                |n| pack.resolve_string(n),
                |id, key| pack.lookup_string_link(id, key),
            )?,
            Source::Protected(pack)
                if nkpi_type == Some(1)
                    || (nkpi_type != Some(3)
                        && (has_magic
                            || crate::core::archive::nkpi::decompiler::is_nkpi_script(raw))) =>
            {
                nkpi_atoms(
                    raw,
                    |n| pack.resolve_string(n),
                    |id, key| pack.lookup_string_link(id, key),
                )?
            }
            _ => {
                // Some plain-text items end in one or more NUL bytes after the
                // final newline. Do not relax general binary detection or strip
                // embedded bytes, and keep the original file read-only here.
                let preview = if item
                    && matches!(source, Source::Classic(_) | Source::Legacy(_))
                    && !has_magic
                    && raw.ends_with(b"\0")
                {
                    let mut trimmed = raw;
                    while trimmed.last() == Some(&0) {
                        trimmed = &trimmed[..trimmed.len() - 1];
                    }
                    if !trimmed.is_empty() && !trimmed.contains(&0) {
                        partial_tail = true;
                        trimmed
                    } else {
                        raw
                    }
                } else {
                    raw
                };
                let Rendered::Text { text: decoded, .. } =
                    source.render_bytes(path, preview, DecompileMode::Compatible, false)
                else {
                    return None;
                };
                let atoms = text_atoms(&decoded, source);
                text = Some(decoded);
                atoms
            }
        };
        let sections = sections(&atoms, path.ends_with(".qst"), item);
        if partial_tail && sections.is_empty() {
            return None;
        }
        Some(Self {
            atoms,
            sections,
            partial_tail,
            text,
        })
    }

    pub fn data(&self, section: &Section) -> &[Atom] {
        &self.atoms[section.direct.clone()]
    }

    pub fn first(&self, name: &str) -> Option<&Section> {
        self.sections.iter().find(|s| s.name == name)
    }

    pub fn all<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a Section> {
        self.sections.iter().filter(move |s| s.name == name)
    }

    pub fn children<'a>(&'a self, section: &'a Section) -> &'a [Section] {
        section.close.map_or(&[][..], |end| {
            let start = self.sections.partition_point(|s| s.tag <= section.tag);
            let end = self.sections.partition_point(|s| s.tag < end);
            &self.sections[start..end]
        })
    }

    pub fn field(&self, name: &str) -> &[Atom] {
        self.first(name).map_or(&[], |section| self.data(section))
    }

    pub fn string(&self, name: &str) -> Option<&str> {
        self.field(name)
            .first()?
            .text()
            .filter(|s| !s.trim().is_empty())
    }

    pub fn nested<'a>(
        &'a self,
        section: &'a Section,
        name: &'a str,
    ) -> impl Iterator<Item = &'a Section> {
        let children = section.close.map_or(&[][..], |end| {
            let start = self.sections.partition_point(|s| s.tag <= section.tag);
            let end = self.sections.partition_point(|s| s.tag < end);
            &self.sections[start..end]
        });
        children.iter().filter(move |child| child.name == name)
    }

    pub fn parent(&self, section: &Section) -> Option<&Section> {
        self.sections[..self.sections.partition_point(|s| s.tag < section.tag)]
            .iter()
            .rev()
            .find(|s| s.close.is_some_and(|end| end > section.tag))
    }
}

fn nkpi_atoms(
    raw: &[u8],
    resolve: impl Fn(i32) -> String,
    resolve_link: impl Fn(i32, &str) -> Option<String>,
) -> Option<Vec<Atom>> {
    use crate::core::archive::nkpi::decompiler::combine_i64;
    use crate::core::script::syntax::parse_string_link;

    let (magic, tokens) = crate::core::archive::nkpi::decompiler::split_token_stream(raw)?;
    let base = if magic { 2 } else { 0 };
    let mut atoms = Vec::with_capacity(tokens.len());
    let mut i = 0usize;
    while i < tokens.len() {
        let [op, bytes @ ..] = tokens[i];
        let n = i32::from_le_bytes(bytes);
        let offset = i * 5 + base;
        if op == 9 && i + 1 < tokens.len() && tokens[i + 1][0] == 9 {
            let lo = i32::from_le_bytes(tokens[i + 1][1..5].try_into().unwrap());
            let v64 = combine_i64(n, lo);
            let value = i32::try_from(v64)
                .map(Value::Int)
                .unwrap_or_else(|_| Value::Text(v64.to_string()));
            atoms.push(Atom {
                value,
                span: offset + 1..offset + 10,
            });
            i += 2;
            continue;
        }
        let value = match op {
            0 | 1 => Value::Int(n),
            2 => Value::Float(f32::from_bits(n as u32)),
            3 | 4 => Value::Tag(resolve(n)),
            5..=7 => Value::Text(resolve(n)),
            8 => {
                let raw_s = resolve(n);
                let resolved = parse_string_link(&raw_s)
                    .and_then(|(id, key)| resolve_link(id, key))
                    .map(|s| s.replace("\\n", "\n"));
                Value::Text(resolved.unwrap_or(raw_s))
            }
            10 => Value::Text(format!("{{{}}}", resolve(n))),
            _ => Value::Other,
        };
        atoms.push(Atom {
            value,
            span: offset + 1..offset + 5,
        });
        i += 1;
    }
    Some(atoms)
}

fn text_atoms(text: &str, source: &Source) -> Vec<Atom> {
    let mut atoms = Vec::new();
    let mut offset = 0;
    let mut string_start = None;
    for line in text.split_inclusive(['\r', '\n']) {
        let (tokens, _) =
            tokenize_line(line.trim_end_matches(['\r', '\n']), string_start.is_some());
        for token in tokens {
            let span = token.range.start + offset..token.range.end + offset;
            let raw = &text[span.clone()];
            let value = match token.kind {
                TokenKind::Tag | TokenKind::CloseTag => Value::Tag(raw.into()),
                TokenKind::Number if !whole_number(text, &span) => Value::Other,
                TokenKind::Number if raw.contains('.') => {
                    raw.parse::<f32>().map_or(Value::Other, Value::Float)
                }
                TokenKind::Number => raw.parse::<i32>().map_or(Value::Other, Value::Int),
                TokenKind::Str => {
                    let start = string_start.take().unwrap_or(span.start + 1);
                    if raw.ends_with('`') && span.end > start {
                        atoms.push(Atom {
                            value: Value::Text(text[start..span.end - 1].into()),
                            span: start.saturating_sub(1)..span.end,
                        });
                    } else if raw == "`" && span.start >= start {
                        atoms.push(Atom {
                            value: Value::Text(text[start..span.start].into()),
                            span: start.saturating_sub(1)..span.end,
                        });
                    } else {
                        string_start = Some(start);
                    }
                    continue;
                }
                TokenKind::Link => {
                    let resolved = crate::core::script::syntax::parse_string_link(raw)
                        .and_then(|(id, key)| source.lookup_string_link(id, key))
                        .filter(|text| !text.is_empty());
                    Value::Text(resolved.unwrap_or_else(|| raw.into()))
                }
                TokenKind::Text if raw.trim().trim_matches('\u{feff}').is_empty() => continue,
                TokenKind::Text => Value::Other,
                TokenKind::Comment | TokenKind::Header => continue,
            };
            atoms.push(Atom { value, span });
        }
        offset += line.len();
    }
    atoms
}

fn sections(atoms: &[Atom], quest: bool, item: bool) -> Vec<Section> {
    let mut open: HashMap<String, Vec<usize>> = HashMap::new();
    let mut sections: Vec<Section> = Vec::new();
    for (idx, atom) in atoms.iter().enumerate() {
        let Value::Tag(raw) = &atom.value else {
            continue;
        };
        if let Some(previous) = sections.last_mut() {
            previous.direct.end = previous.direct.end.min(idx);
        }
        let tag = raw
            .trim()
            .trim_start_matches('[')
            .trim_end_matches(']')
            .to_ascii_lowercase();
        if let Some(name) = tag.strip_prefix('/') {
            if let Some(start) = open
                .get_mut(canonical_tag(name.trim(), quest, item))
                .and_then(Vec::pop)
            {
                sections[start].close = Some(idx);
            }
        } else {
            let name = canonical_tag(tag.trim(), quest, item).to_owned();
            open.entry(name.clone()).or_default().push(sections.len());
            sections.push(Section {
                name,
                tag: idx,
                direct: idx + 1..atoms.len(),
                close: None,
            });
        }
    }
    sections
}

// The early fixed-directory Korean scripts use localized tag names.
fn canonical_tag(tag: &str, quest: bool, item: bool) -> &str {
    let tag = if quest { super::quest::tag(tag) } else { tag };
    if item {
        match tag {
            "정수 자료" => return "int data",
            "문자열 자료" => return "string data",
            "생성 비율" => return "creation rate",
            "아바타 선택 능력치" => return "avatar select ability",
            "스킬 레벨업" => return "skill levelup",
            "쿨타임 그룹" | "쿨타입 그룹" => return "cooltime group",
            "소모 아이템" => return "consume item",
            _ => {}
        }
    }
    match tag {
        "판매 아이템" => "sell item",
        "메시지" => "message",
        "타입" => "type",
        "스킬" => "skill",
        "이름" => "name",
        "영문 이름" => "name2",
        "설명" => "explain",
        "기본 설명" => "basic explain",
        "상세 설명" => "detail explain",
        "플레이버 텍스트" | "플래버 텍스트" => "flavor text",
        "구입비용" => "purchase cost",
        "요구레벨" => "required level",
        "스킬 계열" => "skill class",
        "최대레벨" => "maximum level",
        "성장형 최대레벨" => "growtype maximum level",
        "스킬 적합 성장형" => "skill fitness growtype",
        "정수 자료" => "static data",
        "아이콘" => "icon",
        "작은 얼굴" => "small face",
        "큰 얼굴" => "big face",
        "팝업 얼굴" => "popup face",
        "필드 이미지" => "field image",
        "장비 타입" => "equipment type",
        "서브 타입" => "sub type",
        "소모품 타입" | "스택커블 타입" => "stackable type",
        "사용 가능 직업" => "usable job",
        "최소레벨" => "minimum level",
        "등급" => "grade",
        "가격" => "price",
        "수리비" => "repair price",
        "캐쉬" => "cash",
        "가치" => "value",
        "귀속" => "attach type",
        "무게" => "weight",
        "내구력" => "durability",
        "쿨타임" => "cool time",
        "쿨타입 그룹" => "cooltime group",
        "레어리티" => "rarity",
        "베리에이션" => "variation",
        "레이어" => "layer",
        "대기 모션" => "waiting motion",
        "이동 모션" => "move motion",
        "이동 효과음" => "move wav",
        "세트 아이템 마스터" => "set item master",
        "세트 아이템" => "set item",
        "세트 이름" => "set name",
        "세트 능력" | "세트 능력치" => "set ability",
        "풀세트 설명" => "fullset basic explain",
        "물리 공격" => "physical attack",
        "마법 공격" => "magical attack",
        "물리 방어" => "physical defense",
        "마법 방어" => "magical defense",
        "장비 물리 공격" => "equipment physical attack",
        "장비 마법 공격" => "equipment magical attack",
        "장비 물리 방어" => "equipment physical defense",
        "장비 마법 방어" => "equipment magical defense",
        "공격 속도" => "attack speed",
        "캐스트 속도" => "cast speed",
        "이동 속도" => "move speed",
        "최대 hp" | "hp 최대치" => "hp max",
        "최대 mp" | "mp 최대치" => "mp max",
        "hp 회복 속도" => "hp regen speed",
        "mp 회복 속도" => "mp regen speed",
        "mp 회복 속도 비율" => "mp regen speed rate",
        "힘" => "strength",
        "지능" => "intelligence",
        "체력" => "vitality",
        "정신력" => "spirit",
        "인벤토리 무게 한도" | "인벤토리 한도" => "inventory limit",
        "힛 리커버리" | "히트리커버리" => "hit recovery",
        "점프력" => "jump power",
        "원소속성" => "elemental property",
        "상태변화" => "active status",
        "크리티컬 히트" => "critical hit",
        "스턱" => "stuck",
        "방어력 무시" => "ignore defense",
        "hp흡수" => "hp drain",
        "mp흡수" => "mp drain",
        "화 내성" => "fire resistance",
        "수 내성" => "water resistance",
        "암 내성" => "dark resistance",
        "명 내성" => "light resistance",
        "모든 속성 내성" => "all elemental resistance",
        "슬로우 내성" => "slow resistance",
        "프리즈 내성" => "freeze resistance",
        "포이즌 내성" => "poison resistance",
        "스턴 내성" => "stun resistance",
        "커스 내성" => "curse resistance",
        "블라인드 내성" => "blind resistance",
        "라이트닝 내성" => "lightning resistance",
        "스톤 내성" => "stone resistance",
        "슬립 내성" => "sleep resistance",
        "디엘레먼트 내성" => "deelement resistance",
        "즉사 내성" => "deadlystrike resistance",
        "블리딩 내성" => "bleed resistance",
        "컨퓨즈 내성" => "confuse resistance",
        "홀드 내성" => "hold resistance",
        "모든 상태변화 내성" | "모든 상태이상 내성" | "모든 상태이상 저항" => {
            "all activestatus resistance"
        }
        "관통 내성" => "piercing resistance",
        "스턱 내성" => "stuck resistance",
        _ => tag,
    }
}

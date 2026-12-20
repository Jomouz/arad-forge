// SPDX-License-Identifier: GPL-3.0-only
use std::ops::Range;

use super::{Document, script::Script};
use crate::core::archive::Source;

#[derive(Clone, Debug)]
pub struct DropBand {
    pub level: i32,
    pub gate: i32,
    pub items: Vec<(i32, i32)>,
    pub total_weight: i64,
    spans: Box<[Range<usize>]>,
}

#[derive(Clone, Debug)]
pub struct DropTable {
    pub bands: Vec<DropBand>,
    pub skipped_records: usize,
    prepend_at: usize,
    append_at: Option<usize>,
}

impl DropTable {
    pub fn can_append(&self) -> bool {
        self.append_at.is_some()
    }
}

#[derive(Clone, Copy, Debug)]
pub enum DropEdit {
    InsertBand {
        first: bool,
        level: i32,
        gate: i32,
    },
    UpdateBand {
        band: usize,
        level: i32,
        gate: i32,
    },
    RemoveBand {
        band: usize,
    },
    SetItem {
        band: usize,
        item: Option<usize>,
        id: i32,
        weight: i32,
    },
    RemoveItem {
        band: usize,
        item: usize,
    },
}

pub(super) fn read(script: &Script) -> Result<DropTable, String> {
    let mut sections = script
        .sections
        .iter()
        .filter(|section| section.name == "world drop");
    let first = sections.next().ok_or("未找到 [world drop] 标签")?;
    let mut table = DropTable {
        bands: Vec::new(),
        skipped_records: 0,
        prepend_at: script.atoms[first.tag].span.end,
        append_at: None,
    };
    for section in std::iter::once(first).chain(sections) {
        let data = script.data(section);
        table.append_at = match data.last() {
            Some(last) if last.int() == Some(-1) => Some(last.span.end),
            Some(_) => None,
            None => Some(script.atoms[section.tag].span.end),
        };
        for record in data.split_inclusive(|atom| atom.int() == Some(-1)) {
            let Some((last, data)) = record.split_last() else {
                continue;
            };
            let band = (|| {
                let [level, gate, items @ ..] = data else {
                    return None;
                };
                let (level, gate) = (level.int()?, gate.int()?);
                if last.int() != Some(-1) || level < 0 || gate < 0 || items.len() % 2 != 0 {
                    return None;
                }
                let items: Vec<_> = items
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|[id, weight]| Some((id.int()?, weight.int()?)))
                    .collect::<Option<_>>()?;
                Some(DropBand {
                    level,
                    gate,
                    total_weight: items
                        .iter()
                        .filter(|&&(id, weight)| id > 0 && weight >= 0)
                        .map(|&(_, weight)| i64::from(weight))
                        .sum(),
                    items,
                    spans: record.iter().map(|atom| atom.span.clone()).collect(),
                })
            })();
            match band {
                Some(band) => table.bands.push(band),
                None => table.skipped_records += 1,
            }
        }
    }
    Ok(table)
}

impl Document {
    pub(crate) fn encode_drop(&self, source: &Source, edit: DropEdit) -> Result<Vec<u8>, String> {
        use super::Detail;

        self.check_writable(source)?;
        let Detail::Drops(table) = &self.detail else {
            return Err("当前条目不是世界掉落表".into());
        };
        let text = self.text.as_deref();
        let opcode_bytes = usize::from(text.is_none());
        let band_at = |band| table.bands.get(band).ok_or("掉落档位不存在");
        let patch_number = |span: &Range<usize>, number: i32| {
            let value = if text.is_some() {
                number.to_string().into_bytes()
            } else {
                number.to_le_bytes().to_vec()
            };
            (span.clone(), value)
        };
        let int_tokens = |numbers: &[i32]| {
            let op = if matches!(source, Source::Classic(_)) {
                2
            } else {
                0
            };
            let mut value = Vec::with_capacity(5 * numbers.len());
            for &number in numbers {
                value.push(op);
                value.extend(number.to_le_bytes());
            }
            value
        };
        let remove = |spans: &[Range<usize>]| {
            if text.is_some() {
                spans
                    .iter()
                    .cloned()
                    .map(|span| (span, Vec::new()))
                    .collect()
            } else {
                vec![(
                    spans[0].start - opcode_bytes..spans[spans.len() - 1].end,
                    Vec::new(),
                )]
            }
        };
        let validate_band = |level, gate| {
            if level < 0 || gate < 0 {
                Err("等级和触发值必须是非负整数")
            } else {
                Ok(())
            }
        };
        let patches = match edit {
            DropEdit::InsertBand { first, level, gate } => {
                validate_band(level, gate)?;
                let at = if first {
                    table.prepend_at
                } else {
                    table
                        .append_at
                        .ok_or("表尾存在未结束的档位，请选择首行插入或先修复源脚本")?
                };
                if let Some(text) = text {
                    vec![insert_text_band(text, at, level, gate)]
                } else {
                    vec![(at..at, int_tokens(&[level, gate, -1]))]
                }
            }
            DropEdit::UpdateBand { band, level, gate } => {
                validate_band(level, gate)?;
                let band = band_at(band)?;
                [(level, band.level), (gate, band.gate)]
                    .into_iter()
                    .enumerate()
                    .filter(|&(_, (value, previous))| value != previous)
                    .map(|(i, (value, _))| patch_number(&band.spans[i], value))
                    .collect()
            }
            DropEdit::RemoveBand { band } => remove(&band_at(band)?.spans),
            DropEdit::SetItem {
                band,
                item,
                id,
                weight,
            } => {
                if id <= 0 || weight < 0 {
                    return Err("物品 ID 必须大于 0，权重必须是非负整数".into());
                }
                let band = band_at(band)?;
                if let Some(item) = item {
                    let &(old_id, old_weight) = band.items.get(item).ok_or("掉落物品不存在")?;
                    [(id, old_id), (weight, old_weight)]
                        .into_iter()
                        .enumerate()
                        .filter(|&(_, (value, previous))| value != previous)
                        .map(|(i, (value, _))| patch_number(&band.spans[2 + item * 2 + i], value))
                        .collect()
                } else {
                    let at =
                        band.spans.last().ok_or("找不到掉落档位的结束标记")?.start - opcode_bytes;
                    let value = if text.is_some() {
                        format!("{id}\t{weight}\t").into_bytes()
                    } else {
                        int_tokens(&[id, weight])
                    };
                    vec![(at..at, value)]
                }
            }
            DropEdit::RemoveItem { band, item } => {
                let band = band_at(band)?;
                band.items.get(item).ok_or("掉落物品不存在")?;
                let start = 2 + item * 2;
                remove(&band.spans[start..start + 2])
            }
        };
        self.encode_patches(source, patches)
    }
}

fn insert_text_band(text: &str, at: usize, level: i32, gate: i32) -> (Range<usize>, Vec<u8>) {
    let tail = &text[at..];
    let end = tail.find(['\r', '\n']).unwrap_or(tail.len());
    let (suffix, line_break) = tail.split_at(end);
    let line_break = if line_break.is_empty() {
        text[..at].rfind(['\r', '\n']).map_or("\n", |previous| {
            if text[..=previous].ends_with("\r\n") {
                "\r\n"
            } else {
                &text[previous..=previous]
            }
        })
    } else if line_break.starts_with("\r\n") {
        "\r\n"
    } else {
        &line_break[..1]
    };
    let suffix = suffix.trim_start();
    // Keep trailing whitespace and an inline comment attached to the preceding tag or record.
    let (at, after) = if suffix.is_empty() || suffix.starts_with("//") {
        (at + end, "")
    } else {
        (at, line_break)
    };
    (
        at..at,
        format!("{line_break}{level}\t{gate}\t-1{after}").into_bytes(),
    )
}

// SPDX-License-Identifier: GPL-3.0-only
//! Structured PVF script decompiler (`ScriptFileParser.cs` port) with `PraseInfo.xml` section
//! grouping and Chinese section annotations.

use std::collections::{HashMap, HashSet};
use std::fmt::Write;

use crate::core::archive::classic::compiler::{append_script_tail, format_float};
use crate::core::archive::classic::stringview::StringView;
use crate::core::archive::classic::tables::StringTable;
use crate::core::catalog::dict::{SectionInfo, get_prase_dic};
use crate::core::text::greed;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
enum ScriptType {
    Int = 2,
    IntEx = 3,
    Float = 4,
    Section = 5,
    Command = 6,
    String = 7,
    CommandSeparator = 8,
    StringLinkIndex = 9,
    StringLink = 10,
    Include = 11,
    GreedString,
}

impl ScriptType {
    fn from_u8(v: u8) -> Option<Self> {
        match v {
            2 => Some(Self::Int),
            3 => Some(Self::IntEx),
            4 => Some(Self::Float),
            5 => Some(Self::Section),
            6 => Some(Self::Command),
            7 => Some(Self::String),
            8 => Some(Self::CommandSeparator),
            9 => Some(Self::StringLinkIndex),
            10 => Some(Self::StringLink),
            11 => Some(Self::Include),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct TokenData {
    ty: ScriptType,
    data: i32,
}

impl Default for TokenData {
    fn default() -> Self {
        Self {
            ty: ScriptType::Int,
            data: 0,
        }
    }
}

#[derive(Clone, Debug)]
enum Node {
    Item(TokenData),
    Group(Vec<Node>),
    Section {
        name: String,
        has_end: bool,
        description: String,
        children: Vec<Node>,
    },
}

/// Decompiles a classic `0xB0 0xD0` script into indented `#PVF_File` text + ordered deduplicated
/// section notes `(section_name, description)` from `PraseInfo.xml`.
pub fn decompile_structured(
    file_name: &str,
    strtable: &StringTable,
    strview: &StringView,
    bytes: &[u8],
    len: usize,
    auto_convert_links: bool,
) -> (String, Vec<(String, String)>) {
    let effective_len = len.min(bytes.len());
    let mut items = Vec::new();
    let mut idx = 2usize;
    if effective_len >= 7 {
        let mut next_is_grid = false;
        while idx < effective_len {
            let is_grid = std::mem::take(&mut next_is_grid);
            if bytes[idx] == 11 && idx + 5 < effective_len && bytes[idx + 1] == 7 {
                let data = i32::from_le_bytes(bytes[idx + 2..idx + 6].try_into().unwrap());
                items.push(TokenData {
                    ty: ScriptType::Include,
                    data,
                });
                idx += 6;
                continue;
            }
            if idx + 4 >= effective_len {
                break;
            }
            if let Some(mut ty) = ScriptType::from_u8(bytes[idx]) {
                let data = i32::from_le_bytes(bytes[idx + 1..idx + 5].try_into().unwrap());
                if ty == ScriptType::Section {
                    next_is_grid = strtable.get_str(data).is_some_and(greed::is_tag);
                } else if ty == ScriptType::String && is_grid {
                    ty = ScriptType::GreedString;
                }
                items.push(TokenData { ty, data });
            }
            idx += 5;
        }
    }

    let dic = get_prase_dic(file_name);
    let root = parse_structure(&items, strtable, dic);

    let mut notes = Vec::new();
    let mut seen_notes = HashSet::new();
    collect_notes(&root, &mut seen_notes, &mut notes);

    let mut text = render_root(&root, strtable, strview, auto_convert_links);
    if let Some(tail) = bytes.get(idx..effective_len) {
        append_script_tail(&mut text, tail);
    }
    (text, notes)
}

fn collect_notes(nodes: &[Node], seen: &mut HashSet<String>, out: &mut Vec<(String, String)>) {
    for node in nodes {
        match node {
            Node::Section {
                name,
                description,
                children,
                ..
            } => {
                if !description.is_empty() && seen.insert(name.clone()) {
                    out.push((name.clone(), description.clone()));
                }
                collect_notes(children, seen, out);
            }
            Node::Group(children) => collect_notes(children, seen, out),
            Node::Item(_) => {}
        }
    }
}

fn make_end_tag(section_name: &str) -> String {
    if let Some(rest) = section_name.strip_prefix('[') {
        format!("[/{rest}")
    } else {
        format!("[/{section_name}")
    }
}

fn has_ending(
    items: &[TokenData],
    start_pos: usize,
    end_tag: &str,
    strtable: &StringTable,
) -> bool {
    for item in &items[start_pos..] {
        if item.ty == ScriptType::Section && strtable.get(item.data) == end_tag {
            return true;
        }
    }
    false
}

fn get_section_length(
    items: &[TokenData],
    start_pos: usize,
    has_end: bool,
    end_tag: &str,
    strtable: &StringTable,
) -> usize {
    for (i, item) in items.iter().enumerate().skip(start_pos + 1) {
        if item.ty != ScriptType::Section {
            continue;
        }
        let sname = strtable.get(item.data);
        if !has_end || sname == end_tag {
            return i - start_pos;
        }
    }
    items.len() - start_pos
}

fn parse_structure(
    items: &[TokenData],
    strtable: &StringTable,
    dic: Option<&HashMap<String, SectionInfo>>,
) -> Vec<Node> {
    let mut root = Vec::new();
    let mut pos = 0usize;
    let count = items.len();
    while pos < count {
        let item = items[pos];
        if item.ty == ScriptType::Section {
            let section_name = strtable.get(item.data);
            let end_tag = make_end_tag(&section_name);
            let (description, group_len) = dic
                .and_then(|d| d.get(&section_name))
                .map(|info| (info.description.clone(), info.group_length))
                .unwrap_or_default();
            let has_end = has_ending(items, pos, &end_tag, strtable);
            let pos_section = get_section_length(items, pos, has_end, &end_tag, strtable);
            let slice_len = if has_end {
                (pos_section + 1).min(count - pos)
            } else {
                pos_section.min(count - pos)
            };
            let mut children = Vec::new();
            process_section(
                has_end,
                group_len,
                &mut children,
                &items[pos..pos + slice_len],
                strtable,
                dic,
            );
            root.push(Node::Section {
                name: section_name,
                has_end,
                description,
                children,
            });
            pos += slice_len.max(1);
        } else {
            root.push(Node::Item(item));
            pos += 1;
        }
    }
    root
}

fn process_section(
    parent_has_end: bool,
    parent_group_len: usize,
    out_children: &mut Vec<Node>,
    data_list: &[TokenData],
    strtable: &StringTable,
    dic: Option<&HashMap<String, SectionInfo>>,
) {
    let count = data_list.len();
    let mut i = 0usize;
    while i < count {
        if data_list[i].ty == ScriptType::Section && i != 0 && i + 1 < count {
            let section_name = strtable.get(data_list[i].data);
            let end_tag = make_end_tag(&section_name);
            let (description, group_len) = dic
                .and_then(|d| d.get(&section_name))
                .map(|info| (info.description.clone(), info.group_length))
                .unwrap_or_default();
            let child_has_end = has_ending(data_list, i, &end_tag, strtable);
            let pos_section = get_section_length(data_list, i, child_has_end, &end_tag, strtable);
            let slice_len = if child_has_end {
                (pos_section + 1).min(count - i)
            } else {
                pos_section.min(count - i)
            };
            let mut grand_children = Vec::new();
            process_section(
                child_has_end,
                group_len,
                &mut grand_children,
                &data_list[i..i + slice_len],
                strtable,
                dic,
            );
            out_children.push(Node::Section {
                name: section_name,
                has_end: child_has_end,
                description,
                children: grand_children,
            });
            i += slice_len.max(1);
        } else {
            let can_group = parent_group_len >= 1
                && i != 0
                && i + 1 < count
                && ((parent_has_end && count - i > parent_group_len)
                    || (!parent_has_end && count - i >= parent_group_len));
            if can_group {
                let mut group_children = Vec::new();
                let mut group_count = parent_group_len;
                let mut j = 0usize;
                while j < group_count && i + j < count {
                    let tok = data_list[i + j];
                    group_children.push(Node::Item(tok));
                    if tok.ty == ScriptType::StringLinkIndex {
                        group_count += 1;
                    }
                    j += 1;
                }
                out_children.push(Node::Group(group_children));
                i += j.max(1);
            } else {
                out_children.push(Node::Item(data_list[i]));
                i += 1;
            }
        }
    }
}

fn node_item(node: Option<&Node>) -> TokenData {
    match node {
        Some(Node::Item(d)) => *d,
        _ => TokenData::default(),
    }
}

fn format_item(
    item: TokenData,
    next_item: TokenData,
    strtable: &StringTable,
    strview: &StringView,
    auto_convert_links: bool,
) -> String {
    match item.ty {
        ScriptType::Int => item.data.to_string(),
        ScriptType::Float => format_float(f32::from_bits(item.data as u32)),
        ScriptType::IntEx => format!("{{{}=`{}`}}", item.ty as u8, item.data),
        ScriptType::Section => strtable.get(item.data),
        ScriptType::String => format!("`{}`", strtable.get(item.data)),
        ScriptType::GreedString => format!("`{}`", strtable.get_greed(item.data)),
        ScriptType::Command | ScriptType::CommandSeparator => {
            format!("{{{}=`{}`}}", item.ty as u8, strtable.get(item.data))
        }
        ScriptType::StringLinkIndex => {
            let strname = strtable.get(next_item.data);
            let resolved = strview.get_str_text(item.data, &strname);
            if auto_convert_links {
                format!("`{}`", resolved.replace("\\n", "\n"))
            } else {
                format!("<{}::{}`{}`>", item.data, strname, resolved)
            }
        }
        ScriptType::StringLink => String::new(),
        ScriptType::Include => format!("{{11=`{}`}}", strtable.get(item.data)),
    }
}

fn render_root(
    nodes: &[Node],
    strtable: &StringTable,
    strview: &StringView,
    auto_convert_links: bool,
) -> String {
    let mut sb = String::from("#PVF_File\n");
    for (i, node) in nodes.iter().enumerate() {
        match node {
            Node::Section {
                has_end, children, ..
            } => {
                render_section(
                    &mut sb,
                    *has_end,
                    children,
                    1,
                    strtable,
                    strview,
                    auto_convert_links,
                );
                sb.push('\n');
            }
            Node::Item(item) => {
                sb.push('\n');
                let next = if item.ty == ScriptType::StringLinkIndex {
                    node_item(nodes.get(i + 1))
                } else {
                    TokenData::default()
                };
                sb.push_str(&format_item(
                    *item,
                    next,
                    strtable,
                    strview,
                    auto_convert_links,
                ));
            }
            Node::Group(_) => {}
        }
    }
    sb
}

fn render_section(
    sb: &mut String,
    has_end: bool,
    children: &[Node],
    layer: usize,
    strtable: &StringTable,
    strview: &StringView,
    auto_convert_links: bool,
) {
    if children.is_empty() {
        return;
    }
    let count = if has_end {
        children.len().saturating_sub(1)
    } else {
        children.len()
    };
    sb.push('\n');
    for _ in 0..layer.saturating_sub(1) {
        sb.push('\t');
    }
    sb.push_str(&format_item(
        node_item(children.first()),
        TokenData::default(),
        strtable,
        strview,
        auto_convert_links,
    ));

    for index in 1..count {
        match &children[index] {
            Node::Section {
                has_end: ch_end,
                children: ch_kids,
                ..
            } => {
                render_section(
                    sb,
                    *ch_end,
                    ch_kids,
                    layer + 1,
                    strtable,
                    strview,
                    auto_convert_links,
                );
            }
            Node::Group(group) => {
                sb.push('\n');
                for _ in 0..layer {
                    sb.push('\t');
                }
                for (gi, gnode) in group.iter().enumerate() {
                    let gitem = node_item(Some(gnode));
                    let next = if gitem.ty == ScriptType::StringLinkIndex {
                        node_item(group.get(gi + 1))
                    } else {
                        TokenData::default()
                    };
                    let _ = write!(
                        sb,
                        "{}\t",
                        format_item(gitem, next, strtable, strview, auto_convert_links)
                    );
                }
            }
            Node::Item(item) => {
                if index == 1 {
                    sb.push('\n');
                    for _ in 0..layer {
                        sb.push('\t');
                    }
                } else if item.ty == ScriptType::Int || item.ty == ScriptType::Float {
                    sb.push('\t');
                } else {
                    sb.push('\n');
                    for _ in 0..layer {
                        sb.push('\t');
                    }
                }
                let next = if item.ty == ScriptType::StringLinkIndex {
                    node_item(children.get(index + 1))
                } else {
                    TokenData::default()
                };
                sb.push_str(&format_item(
                    *item,
                    next,
                    strtable,
                    strview,
                    auto_convert_links,
                ));
            }
        }
    }

    if has_end && let Some(last_node) = children.get(count) {
        sb.push('\n');
        for _ in 0..layer.saturating_sub(1) {
            sb.push('\t');
        }
        match last_node {
            Node::Section {
                has_end: ch_end,
                children: ch_kids,
                ..
            } => {
                render_section(
                    sb,
                    *ch_end,
                    ch_kids,
                    layer + 1,
                    strtable,
                    strview,
                    auto_convert_links,
                );
            }
            other => {
                sb.push_str(&format_item(
                    node_item(Some(other)),
                    TokenData::default(),
                    strtable,
                    strview,
                    auto_convert_links,
                ));
            }
        }
    }
}

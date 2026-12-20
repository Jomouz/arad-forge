// SPDX-License-Identifier: GPL-3.0-only
//! Local PVF cash-shop resources. Record widths are checked before exposing edits.

use std::{
    collections::{HashMap, HashSet},
    ops::Range,
};

use crate::core::archive::Source;

use super::{
    Detail, Document, GameIndex, NumberField, ScriptPatch, encode_binary_int_span,
    script::{Atom, Script},
    splice,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CashShopFormat {
    Standalone,
    Indexed,
    Catalog,
}

impl CashShopFormat {
    pub fn label(self) -> &'static str {
        match self {
            Self::Standalone => "独立商城 SHP",
            Self::Indexed => "LST 索引商城",
            Self::Catalog => "NewCashShop 图录",
        }
    }
}

#[derive(Clone, Debug)]
pub struct CashShop {
    pub format: CashShopFormat,
    pub sections: Vec<CashSection>,
    pub metadata: Vec<String>,
    pub rules: Vec<CashRule>,
    pub buttons: Option<CashButtons>,
    reserved_ids: HashSet<i32>,
}

#[derive(Clone, Debug)]
pub struct CashButtons {
    pub order: Vec<String>,
    spans: Vec<Range<usize>>,
    insert_at: usize,
}

impl CashButtons {
    pub const KNOWN: [&str; 9] = [
        "event",
        "hotandnew",
        "package",
        "avatar",
        "item",
        "creature",
        "mileage",
        "derivative",
        "exit",
    ];
}

#[derive(Clone, Debug)]
pub struct CashSection {
    pub tag: String,
    pub group: Option<i32>,
    /// None indicates a recognized tag whose record layout could not be verified.
    pub products: Option<Vec<CashProduct>>,
    insert_at: usize,
}

impl CashSection {
    pub fn is_weapon_avatar(&self) -> bool {
        self.tag == "weapon avatar"
    }

    pub fn accepts_gift_boxes(&self) -> bool {
        matches!(
            self.tag.strip_prefix("national ").unwrap_or(&self.tag),
            "package"
                | "regular package"
                | "community package"
                | "season package"
                | "package related"
                | "charac premium package"
                | "item"
                | "sell item"
        )
    }
}

impl CashShop {
    pub fn listing_template(&self, section: usize) -> Option<&CashProduct> {
        let target = self.sections.get(section)?;
        let rows = target.products.as_ref()?;
        if let Some(first) = rows.first() {
            return Some(first);
        }
        // An empty group carries no record width. Borrow only from an
        // unambiguous same-tag table in this resource.
        let mut candidates = self.sections.iter().filter(|other| {
            other.tag == target.tag && other.products.as_ref().is_some_and(|rows| !rows.is_empty())
        });
        let other = candidates.next()?;
        if candidates.next().is_some() {
            return None;
        }
        let rows = other.products.as_ref()?;
        let first = rows.first()?;
        rows.iter()
            .all(|row| {
                row.extra.len() == first.extra.len() && row.fields.len() == first.fields.len()
            })
            .then_some(first)
    }

    pub fn next_listing_id(&self) -> Option<i32> {
        self.reserved_ids
            .iter()
            .copied()
            .max()
            .unwrap_or(0)
            .max(0)
            .checked_add(1)
    }

    pub fn listing_id_available(&self, id: i32) -> bool {
        id > 0 && !self.reserved_ids.contains(&id)
    }

    pub fn weapon_avatar_jobs(source: &Source, path: &str) -> Vec<String> {
        Script::read(source, path).map_or_else(Vec::new, |script| {
            script
                .field("usable job")
                .iter()
                .filter_map(Atom::text)
                .map(|job| job.trim_matches(['[', ']']).to_owned())
                .collect()
        })
    }
}

#[derive(Clone, Debug)]
pub struct CashProduct {
    pub id: i32,
    pub item: i32,
    pub name: String,
    pub price: Option<i32>,
    pub fields: Vec<NumberField>,
    pub extra: Vec<String>,
    atoms: Range<usize>,
    caption: Option<Range<usize>>,
}

impl CashProduct {
    pub(super) fn owns_numeric(&self, field: &NumberField) -> bool {
        !matches!(field.label.as_str(), "商品编号" | "物品 ID") && self.fields.contains(field)
    }

    pub fn price_unit(&self) -> &'static str {
        if self.fields.iter().any(|field| field.label == "里程价格") {
            "里程"
        } else {
            "点券"
        }
    }
}

#[derive(Clone, Debug)]
pub struct CashRule {
    pub kind: CashRuleKind,
    ids: Vec<(i32, Range<usize>)>,
    insert_at: usize,
}

impl CashRule {
    pub fn blocks(&self, id: i32) -> bool {
        self.ids.binary_search_by_key(&id, |&(n, _)| n).is_ok()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "gui", derive(serde::Serialize, serde::Deserialize))]
pub enum CashRuleKind {
    Cart,
    Gift,
}

impl CashRuleKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Cart => "禁止加入购物车",
            Self::Gift => "禁止赠送",
        }
    }
}

#[derive(Clone, Debug)]
pub enum CashEdit {
    Buttons(Vec<String>),
    Append {
        section: usize,
        listings: Vec<CashListing>,
        gift_boxes: bool,
    },
    Listing {
        section: usize,
        row: usize,
        item: i32,
        item_path: String,
        append_id: Option<i32>,
        price: Option<i32>,
    },
    Rule {
        kind: CashRuleKind,
        section: usize,
        row: usize,
        blocked: bool,
    },
}

#[derive(Clone, Debug)]
pub struct CashListing {
    pub id: i32,
    pub item: i32,
    pub price: Option<i32>,
}

impl Document {
    pub(crate) fn encode_cash(&self, source: &Source, edit: &CashEdit) -> Result<Vec<u8>, String> {
        self.check_writable(source)?;
        let Detail::CashShop(shop) = &self.detail else {
            return Err("当前条目不是商城".into());
        };
        let (section, row, item, item_path, append_id, price) = match edit {
            CashEdit::Buttons(order) => return self.encode_cash_buttons(source, shop, order),
            CashEdit::Append {
                section,
                listings,
                gift_boxes,
            } => {
                return self.append_cash_listings(
                    source,
                    shop,
                    *section,
                    listings,
                    *gift_boxes,
                    None,
                );
            }
            CashEdit::Rule {
                section,
                row,
                kind,
                blocked,
            } => {
                return self.encode_cash_form(source, *section, *row, &[], &[(*kind, *blocked)]);
            }
            CashEdit::Listing {
                section,
                row,
                item,
                item_path,
                append_id,
                price,
            } => (*section, *row, *item, item_path, *append_id, *price),
        };
        let rows = shop
            .sections
            .get(section)
            .and_then(|section| section.products.as_ref())
            .ok_or("当前分类没有可编辑的商品表")?;
        let product = rows.get(row).ok_or("当前商品不存在")?;
        let listing = CashListing {
            id: append_id.unwrap_or(product.id),
            item,
            price,
        };
        if append_id.is_some() {
            return self.append_cash_listings(
                source,
                shop,
                section,
                &[listing],
                false,
                Some((row, item_path)),
            );
        }
        let indexed = GameIndex::listed_items(source, |id| id == item && id > 0);
        if !indexed.iter().any(|entry| entry.path == *item_path) {
            return Err("请选择 PVF 中存在的物品".into());
        }
        check_item_kind(source, &shop.sections[section], item_path, false)?;
        let patches = self.cash_listing_changes(source, product, &listing, item_path, false)?;
        let bytes = self.encode_patches(source, patches)?;
        let parsed = self.reparse_cash(source, shop, &bytes)?;
        let valid = parsed
            .sections
            .get(section)
            .and_then(|s| s.products.as_ref())
            .is_some_and(|products| {
                products.len() == rows.len()
                    && products.get(row).is_some_and(|product| {
                        product.id == rows[row].id
                            && product.item == item
                            && price.is_none_or(|price| product.price == Some(price))
                    })
            });
        valid
            .then_some(bytes)
            .ok_or_else(|| "修改后的商城记录与预期不符".into())
    }

    /// Collect all patches against the same original offsets before changing any bytes.
    pub(crate) fn encode_cash_form(
        &self,
        source: &Source,
        section: usize,
        row: usize,
        numbers: &[(&NumberField, &str)],
        changes: &[(CashRuleKind, bool)],
    ) -> Result<Vec<u8>, String> {
        self.check_writable(source)?;
        let Detail::CashShop(shop) = &self.detail else {
            return Err("当前条目不是商城".into());
        };
        let product = shop
            .sections
            .get(section)
            .and_then(|section| section.products.as_ref())
            .and_then(|products| products.get(row))
            .ok_or("当前商品不存在")?;
        let mut patches = self.numeric_patches(numbers, |field| product.owns_numeric(field))?;
        if changes.is_empty() && !self.cash_numeric_edit_needs_check(shop, &patches) {
            return self.encode_patches(source, patches);
        }
        // Rules address a listing ID globally, not a row. A duplicate would
        // silently change a second product when applying just this form.
        if !changes.is_empty()
            && shop
                .sections
                .iter()
                .filter_map(|section| section.products.as_ref())
                .flatten()
                .filter(|row| row.id == product.id)
                .nth(1)
                .is_some()
        {
            return Err("商品编号重复，无法单独修改该商品的按钮规则".into());
        }
        for (i, &(kind, blocked)) in changes.iter().enumerate() {
            if changes[..i].iter().any(|&(other, _)| other == kind) {
                return Err("同一按钮规则不能重复提交".into());
            }
            let mut rules = shop.rules.iter().filter(|rule| rule.kind == kind);
            let rule = rules.next().ok_or("此商城未声明该按钮规则")?;
            if product.id <= 0 || rules.next().is_some() {
                return Err("此商品的按钮规则无法确定".into());
            }
            if rule.blocks(product.id) == blocked {
                continue;
            }
            if blocked {
                let at = rule.insert_at;
                let bytes = if self.text.is_some() {
                    let newline = self.cash_newline();
                    format!("{newline}{}{newline}", product.id).into_bytes()
                } else {
                    let op = if matches!(source, Source::Classic(_)) {
                        2
                    } else {
                        0
                    };
                    let mut bytes = vec![op];
                    bytes.extend(product.id.to_le_bytes());
                    bytes
                };
                patches.push((at..at, bytes));
            } else {
                for (id, span) in &rule.ids {
                    if *id == product.id {
                        let start = span.start - usize::from(self.text.is_none());
                        patches.push((start..span.end, Vec::new()));
                    }
                }
            }
        }
        if patches.is_empty() {
            return Ok(self.original.clone());
        }
        let bytes = self.encode_patches(source, patches)?;
        let parsed = self.checked_cash_layout(source, shop, &bytes)?;
        for &(kind, blocked) in changes {
            if !parsed
                .rules
                .iter()
                .any(|rule| rule.kind == kind && rule.blocks(product.id) == blocked)
            {
                return Err("修改后的商城按钮规则与预期不符".into());
            }
        }
        Ok(bytes)
    }

    fn reparse_cash(
        &self,
        source: &Source,
        shop: &CashShop,
        bytes: &[u8],
    ) -> Result<CashShop, String> {
        let script = Script::parse(source, &self.path, bytes).ok_or("修改后的商城脚本无法解析")?;
        read(
            &script,
            shop.format,
            is_mileage_catalog(&self.path),
            script.text.as_ref().map_or(bytes.len(), String::len),
        )
    }

    pub(super) fn cash_numeric_edit_needs_check(
        &self,
        shop: &CashShop,
        patches: &[ScriptPatch],
    ) -> bool {
        // Compiled numeric edits keep their opcodes. The avatar table is
        // the only compiled layout that infers row width from integer values.
        !patches.is_empty()
            && (self.text.is_some()
                || shop.sections.iter().any(|section| {
                    if !matches!(
                        section
                            .tag
                            .strip_prefix("national ")
                            .unwrap_or(&section.tag),
                        "avatar" | "dont trade avatar"
                    ) {
                        return false;
                    }
                    let Some(rows) = section.products.as_ref() else {
                        return false;
                    };
                    rows.first().zip(rows.last()).is_some_and(|(first, last)| {
                        patches.iter().any(|(span, _)| {
                            first.atoms.start <= span.start && span.end <= last.atoms.end
                        })
                    })
                }))
    }

    pub(super) fn checked_cash_layout(
        &self,
        source: &Source,
        shop: &CashShop,
        bytes: &[u8],
    ) -> Result<CashShop, String> {
        let parsed = self.reparse_cash(source, shop, bytes)?;
        let shape = |section: &CashSection| {
            section.products.as_ref().map(|rows| {
                rows.first()
                    .map(|row| (rows.len(), row.fields.len(), row.extra.len()))
            })
        };
        if shop.sections.len() != parsed.sections.len()
            || shop
                .sections
                .iter()
                .zip(&parsed.sections)
                .any(|(before, after)| {
                    before.tag != after.tag
                        || before.group != after.group
                        || shape(before) != shape(after)
                })
        {
            return Err("修改会使商城商品记录的结构无法确认".into());
        }
        Ok(parsed)
    }

    fn cash_newline(&self) -> &'static str {
        if self.text.as_ref().is_some_and(|text| text.contains("\r\n")) {
            "\r\n"
        } else {
            "\n"
        }
    }

    fn cash_listing_changes(
        &self,
        source: &Source,
        template: &CashProduct,
        listing: &CashListing,
        item_path: &str,
        append: bool,
    ) -> Result<Vec<ScriptPatch>, String> {
        let mut changes = Vec::new();
        let price_label = if template.price_unit() == "里程" {
            "里程价格"
        } else {
            "点券价格"
        };
        for (label, value) in [
            ("商品编号", append.then_some(listing.id)),
            ("物品 ID", Some(listing.item)),
            (price_label, listing.price),
        ] {
            if let Some(value) = value {
                let field = template
                    .fields
                    .iter()
                    .find(|f| f.label == label)
                    .ok_or_else(|| format!("当前商品没有{label}字段"))?;
                if value < 0 {
                    return Err(format!("{label}不能是负数"));
                }
                let bytes = if self.text.is_some() {
                    value.to_string().into_bytes()
                } else {
                    encode_binary_int_span(value, field.span.len())
                };
                changes.push((field.span.clone(), bytes));
            }
        }
        if listing.item != template.item
            && let Some(caption) = &template.caption
        {
            changes.push(self.cash_caption(source, item_path, caption)?);
        }
        Ok(changes)
    }

    fn append_cash_listings(
        &self,
        source: &Source,
        shop: &CashShop,
        section: usize,
        listings: &[CashListing],
        gift_boxes: bool,
        selected_template: Option<(usize, &str)>,
    ) -> Result<Vec<u8>, String> {
        if listings.is_empty() {
            return Err("请选择要上架的物品".into());
        }
        let target = shop.sections.get(section).ok_or("商城分类不存在")?;
        if gift_boxes && !target.accepts_gift_boxes() {
            return Err("当前分类没有礼盒上架入口".into());
        }
        let rows = target
            .products
            .as_ref()
            .ok_or("当前分类没有可编辑的商品表")?;
        let template = match selected_template {
            Some((row, _)) => rows.get(row),
            None => shop.listing_template(section),
        }
        .ok_or("当前分类没有可用的商品模板")?;
        let requested: HashSet<_> = listings.iter().map(|listing| listing.item).collect();
        let mut indexed: HashMap<i32, Vec<String>> = HashMap::new();
        for entry in GameIndex::listed_items(source, |id| requested.contains(&id)) {
            if let Some(id) = entry.id {
                indexed.entry(id).or_default().push(entry.path);
            }
        }
        let prefer_equ = target.is_weapon_avatar()
            || matches!(
                target.tag.strip_prefix("national ").unwrap_or(&target.tag),
                "avatar" | "dont trade avatar" | "weapon avatar"
            );
        let mut ids = HashSet::with_capacity(listings.len());
        let mut items: HashSet<_> = if gift_boxes {
            rows.iter().map(|row| row.item).collect()
        } else {
            HashSet::new()
        };
        let start = template.atoms.start - usize::from(self.text.is_none());
        let base = self
            .text
            .as_deref()
            .map_or(self.original.as_slice(), str::as_bytes);
        let mut inserted = Vec::new();
        let newline = self.cash_newline().as_bytes();
        for listing in listings {
            if !shop.listing_id_available(listing.id) || !ids.insert(listing.id) {
                return Err(format!("商品编号 {} 必须为尚未使用的正整数", listing.id));
            }
            let candidates = indexed
                .get(&listing.item)
                .filter(|_| listing.item > 0)
                .ok_or_else(|| format!("找不到物品 ID {}", listing.item))?;
            let path = if let Some((_, expected)) = selected_template {
                candidates
                    .iter()
                    .find(|p| p.as_str() == expected)
                    .ok_or_else(|| "请选择 PVF 中存在的物品".to_owned())?
            } else if prefer_equ {
                candidates
                    .iter()
                    .find(|p| p.ends_with(".equ"))
                    .or_else(|| candidates.last())
                    .ok_or_else(|| format!("找不到物品 ID {}", listing.item))?
            } else {
                candidates
                    .last()
                    .ok_or_else(|| format!("找不到物品 ID {}", listing.item))?
            };
            if gift_boxes && !items.insert(listing.item) {
                return Err(format!("物品 {} 已在当前分类或本批次中", listing.item));
            }
            check_item_kind(source, target, path, gift_boxes)
                .map_err(|error| format!("物品 {}：{error}", listing.item))?;
            let changes = self
                .cash_listing_changes(source, template, listing, path, true)?
                .into_iter()
                .map(|(range, value)| (range.start - start..range.end - start, value))
                .collect();
            if self.text.is_some() {
                inserted.extend_from_slice(newline);
            }
            inserted.extend(splice(&base[start..template.atoms.end], changes)?);
        }
        if self.text.is_some() {
            inserted.extend_from_slice(newline);
        }
        let at = target.insert_at;
        let bytes = self.encode_patches(source, vec![(at..at, inserted)])?;
        let parsed = self.reparse_cash(source, shop, &bytes)?;
        let valid = parsed
            .sections
            .get(section)
            .filter(|section| section.tag == target.tag && section.group == target.group)
            .and_then(|section| section.products.as_ref())
            .and_then(|products| products.get(rows.len()..))
            .is_some_and(|added| {
                added.len() == listings.len()
                    && added.iter().zip(listings).all(|(product, listing)| {
                        product.id == listing.id
                            && product.item == listing.item
                            && product.price == listing.price.or(template.price)
                            && product.extra == template.extra
                    })
            });
        valid
            .then_some(bytes)
            .ok_or_else(|| "新增的商城记录与预期不符".into())
    }

    fn encode_cash_buttons(
        &self,
        source: &Source,
        shop: &CashShop,
        order: &[String],
    ) -> Result<Vec<u8>, String> {
        let buttons = shop.buttons.as_ref().ok_or("此商城没有可编辑的按钮列表")?;
        let unique: HashSet<_> = order.iter().collect();
        if unique.len() != order.len() {
            return Err("商城按钮不可重复".into());
        }
        if order.is_empty() {
            return Err("至少保留一个商城按钮".into());
        }
        let text = self.text.as_deref();
        let newline = if text.is_some_and(|text| text.contains("\r\n")) {
            "\r\n"
        } else {
            "\n"
        };
        let base = text.map_or(self.original.as_slice(), str::as_bytes);
        let spans: Vec<_> = buttons
            .spans
            .iter()
            .map(|span| {
                let start = if text.is_none() && matches!(source, Source::Classic(_)) {
                    classic_text_token_start(base, span.start)
                } else {
                    span.start
                };
                start..span.end
            })
            .collect();
        let mut tokens = Vec::with_capacity(order.len());
        for name in order {
            if let Some(i) = buttons.order.iter().position(|existing| existing == name) {
                tokens.push(base[spans[i].clone()].to_vec());
                continue;
            }
            if !CashButtons::KNOWN.contains(&name.as_str()) {
                return Err(format!("无法识别商城按钮 {name}"));
            }
            if text.is_some() {
                tokens.push(format!("`{name}`").into_bytes());
                continue;
            }
            let (opcode, id) = match source {
                Source::Classic(pack) => (
                    7,
                    pack.strtable
                        .get_index(name)
                        .and_then(|id| i32::try_from(id).ok()),
                ),
                Source::Nkpi(pack) => {
                    let id = pack.lookup_existing_string_ids(&[(name, false)])[0];
                    (5, id)
                }
                Source::Protected(pack) => {
                    let id = pack.lookup_existing_string_ids(&[(name, false)])[0];
                    (5, id)
                }
                _ => (0, None),
            };
            let id = id.ok_or_else(|| format!("当前 PVF 字符串表没有按钮 {name}"))?;
            let mut token = vec![opcode];
            token.extend(id.to_le_bytes());
            tokens.push(token);
        }
        let mut patches: Vec<_> = spans
            .iter()
            .enumerate()
            .filter_map(|(i, span)| {
                let next = tokens.get(i).map_or(&[][..], Vec::as_slice);
                (base[span.clone()] != *next).then(|| (span.clone(), next.to_vec()))
            })
            .collect();
        if tokens.len() > spans.len() {
            let mut added = Vec::new();
            for token in &tokens[spans.len()..] {
                if text.is_some() {
                    added.extend_from_slice(newline.as_bytes());
                }
                added.extend_from_slice(token);
            }
            let at = buttons.insert_at;
            patches.push((at..at, added));
        }
        let bytes = self.encode_patches(source, patches)?;
        let updated =
            Script::parse(source, &self.path, &bytes).ok_or("修改后的商城脚本无法解析")?;
        read_buttons(&updated)
            .filter(|parsed| parsed.order == order)
            .map(|_| bytes)
            .ok_or_else(|| "修改后的商城按钮顺序与预期不符".into())
    }

    fn cash_caption(
        &self,
        source: &Source,
        item_path: &str,
        span: &Range<usize>,
    ) -> Result<ScriptPatch, String> {
        let item_raw = source.read_file(item_path);
        let item = Script::parse(source, item_path, &item_raw).ok_or("无法读取物品名称")?;
        let atom = ["name", "name2"]
            .into_iter()
            .find_map(|key| {
                item.field(key)
                    .first()
                    .filter(|atom| atom.text().is_some_and(|v| !v.trim().is_empty()))
            })
            .ok_or("物品脚本没有可引用的名称")?;
        let name = atom.text().unwrap();
        if self.text.is_some() {
            if name.contains(['`', '\r', '\n', '\0']) {
                return Err("物品名称包含无法写入商城脚本的字符".into());
            }
            return Ok((span.clone(), format!("`{name}`").into_bytes()));
        }
        let mut start = span.start - 1;
        let previous = self.original[start];
        let (name_id, opcode) = match source {
            Source::Classic(pack) => {
                let id = pack
                    .strtable
                    .get_index(name)
                    .and_then(|id| i32::try_from(id).ok())
                    .ok_or("物品名称不在当前封包字符串表中，请在源脚本中替换该商品")?;
                start = classic_text_token_start(&self.original, start);
                (id.to_le_bytes().to_vec(), 7)
            }
            Source::Nkpi(_) | Source::Protected(_)
                if item.text.is_none()
                    && (5..=8).contains(&previous)
                    && item_raw
                        .get(atom.span.start.saturating_sub(1))
                        .is_some_and(|op| (5..=8).contains(op)) =>
            {
                let item_op = item_raw[atom.span.start - 1];
                (item_raw[atom.span.clone()].to_vec(), item_op)
            }
            Source::Nkpi(pack) if item.text.is_some() && (5..=8).contains(&previous) => {
                let id = pack
                    .lookup_existing_string_ids(&[(name, false)])
                    .into_iter()
                    .next()
                    .flatten()
                    .ok_or("物品名称不在当前封包字符串池中，请在源脚本中替换该商品")?;
                let op = if matches!(previous, 5 | 6) {
                    previous
                } else {
                    5
                };
                (id.to_le_bytes().to_vec(), op)
            }
            Source::Protected(pack) if item.text.is_some() && (5..=8).contains(&previous) => {
                let id = pack
                    .lookup_existing_string_ids(&[(name, false)])
                    .into_iter()
                    .next()
                    .flatten()
                    .ok_or("物品名称不在当前封包字符串池中，请在源脚本中替换该商品")?;
                let op = if matches!(previous, 5 | 6) {
                    previous
                } else {
                    5
                };
                (id.to_le_bytes().to_vec(), op)
            }
            _ => return Err("当前脚本无法引用该物品名称，请在源脚本中替换该商品".into()),
        };
        let mut bytes = vec![opcode];
        bytes.extend(name_id);
        Ok((start..span.end, bytes))
    }
}

fn classic_text_token_start(raw: &[u8], opcode_at: usize) -> usize {
    if opcode_at >= 7 && raw[opcode_at] == 10 && raw[opcode_at - 5] == 9 {
        opcode_at - 5
    } else {
        opcode_at
    }
}

fn check_item_kind(
    source: &Source,
    section: &CashSection,
    path: &str,
    gift_box: bool,
) -> Result<(), String> {
    if !section.is_weapon_avatar() && !gift_box {
        return Ok(());
    }
    let script = Script::read(source, path).ok_or("无法读取物品类型")?;
    let value = |tag| {
        script
            .field(tag)
            .first()
            .and_then(Atom::text)
            .unwrap_or_default()
    };
    if section.is_weapon_avatar() {
        let eq_type = value("equipment type")
            .trim()
            .trim_matches(['[', ']', '`'])
            .to_ascii_lowercase();
        if eq_type != "weapon avatar" && eq_type != "무기 아바타" {
            return Err("武器装扮分类要求物品的装备类型为武器装扮".into());
        }
    }
    if gift_box
        && !matches!(
            value("stackable type"),
            "[booster]"
                | "[booster selection]"
                | "[booster random]"
                | "[cera booster]"
                | "[cera package]"
                | "[usable cera package]"
                | "[grouped random box]"
                | "[lucky box]"
                | "[new lucky box]"
                | "[new lucky box gold]"
                | "[retry booster]"
                | "[smart drop]"
                | "[multi upgradable legacy]"
                | "[upgradable legacy]"
        )
    {
        return Err("批量上架礼盒要求物品已在 PVF 中定义为礼盒或礼包".into());
    }
    Ok(())
}

fn read_buttons(script: &Script) -> Option<CashButtons> {
    let mut sections = script
        .sections
        .iter()
        .filter(|s| s.name == "shop button list and sequence");
    let section = sections.next()?;
    if sections.next().is_some() {
        return None;
    }
    let atoms = script.data(section);
    let order = atoms
        .iter()
        .map(|atom| Some(atom.text()?.to_owned()))
        .collect::<Option<_>>()?;
    let spans: Vec<_> = atoms
        .iter()
        .map(|atom| atom.span.start - usize::from(script.text.is_none())..atom.span.end)
        .collect();
    let insert_at = spans
        .last()
        .map_or(script.atoms[section.tag].span.end, |span| span.end);
    Some(CashButtons {
        order,
        spans,
        insert_at,
    })
}

fn bare_catalog_stem(path: &str) -> Option<&str> {
    let rest = path.strip_prefix("etc/")?;
    let name = match rest.split_once('/') {
        None => rest,
        Some(("eventcharacter", file)) if !file.contains('/') => file,
        _ => return None,
    };
    let (stem, extension) = name.split_once(".etc")?;
    let valid_ext = extension.is_empty()
        || extension.strip_prefix('.').is_some_and(|lang| {
            lang.len() == 3 && lang.bytes().all(|byte| byte.is_ascii_lowercase())
        });
    if !valid_ext {
        return None;
    }
    Some(
        stem.strip_prefix("(r)")
            .or_else(|| stem.strip_prefix("(f)"))
            .unwrap_or(stem),
    )
}

pub(super) fn is_catalog(path: &str) -> bool {
    bare_catalog_stem(path).is_some_and(|bare| {
        matches!(
            bare,
            "newcashshop"
                | "ori_newcashshop"
                | "newcashshop_nexon"
                | "cerashop"
                | "cerashop_first"
                | "cerashop_devtest"
                | "cerashop_chn"
                | "mileageshop"
                | "mileageshop_chn"
                | "mileageshop_devtest"
        )
    })
}

pub(super) fn is_mileage_catalog(path: &str) -> bool {
    bare_catalog_stem(path).is_some_and(|bare| {
        matches!(
            bare,
            "mileageshop" | "mileageshop_chn" | "mileageshop_devtest"
        )
    })
}

pub(super) fn is_shop_file(path: &str) -> bool {
    path.starts_with("cashshop/") && path.ends_with(".shp")
}

pub(super) fn format(source: &Source, path: &str) -> Option<CashShopFormat> {
    if is_catalog(path) {
        return Some(CashShopFormat::Catalog);
    }
    if !is_shop_file(path) {
        return None;
    }
    Some(if GameIndex::cash_shop_is_listed(source, path) {
        CashShopFormat::Indexed
    } else {
        CashShopFormat::Standalone
    })
}

const SALE: &[&str] = &[
    "商品编号",
    "物品 ID",
    "数量",
    "金币价格",
    "奖牌价格",
    "点券价格",
];
const MILEAGE_SALE: &[&str] = &[
    "商品编号",
    "物品 ID",
    "数量",
    "金币价格",
    "里程价格",
    "点券价格",
];
const PACKAGE: &[&str] = &["商品编号", "物品 ID", "金币价格", "奖牌价格", "点券价格"];
const MILEAGE_PACKAGE: &[&str] = &["商品编号", "物品 ID", "金币价格", "里程价格", "点券价格"];
const AVATAR: &[&str] = &[
    "商品编号",
    "物品 ID",
    "期限代码",
    "推广标记",
    "限购组",
    "年龄限制",
];
const PRICED_AVATAR: &[&str] = &[
    "商品编号",
    "物品 ID",
    "期限代码",
    "金币价格",
    "奖牌价格",
    "点券价格",
];
const MILEAGE_PRICED_AVATAR: &[&str] = &[
    "商品编号",
    "物品 ID",
    "期限代码",
    "金币价格",
    "里程价格",
    "点券价格",
];
const PRICED_AVATAR_CN_TAIL: &[&str] = &["推广标记", "限购组", "年龄限制"];
const WEAPON_AVATAR: &[&str] = &["商品编号", "物品 ID", "点券价格"];
const MILEAGE_WEAPON_AVATAR: &[&str] = &["商品编号", "物品 ID", "里程价格"];
const MILEAGE: &[&str] = &["商品编号", "兑换类型", "物品 ID", "数量", "里程价格"];

#[derive(Clone, Copy)]
enum Layout {
    Sale,
    Coin,
    Item,
    Visual,
    Package,
    PremiumPackage,
    AvatarPack,
    Avatar,
    AvatarGacha,
    WeaponAvatar,
    Mileage,
}

impl Layout {
    fn for_tag(tag: &str, format: CashShopFormat) -> Option<Self> {
        Some(match tag.strip_prefix("national ").unwrap_or(tag) {
            "sell item" => Self::Sale,
            "coin" | "avatar coin" => Self::Coin,
            "item"
            | "item event"
            | "item event second category"
            | "item event third category"
            | "item second"
            | "item etc"
            | "item mod or ext"
            | "item period or contract"
            | "avatar dye"
            | "avatar cube"
            | "community item"
            | "material"
            | "recoveryitem"
            | "package related"
            | "extend"
            | "premium"
            | "selectable character premium"
            | "privilege service"
            | "creature"
            | "creature coupon"
            | "cargo upgrade kit"
            | "cho service" => Self::Item,
            "visual" => Self::Visual,
            "package" | "regular package" | "community package" | "season package" => Self::Package,
            "charac premium package" => Self::PremiumPackage,
            "package avatar pack" => Self::AvatarPack,
            "avatar" | "dont trade avatar" => Self::Avatar,
            "avatar list" => Self::AvatarGacha,
            "weapon avatar" if format == CashShopFormat::Catalog => Self::WeaponAvatar,
            "mileage item" => Self::Mileage,
            _ => return None,
        })
    }

    fn parse(self, atoms: &[Atom], is_mileage: bool) -> Option<Vec<CashProduct>> {
        if atoms.is_empty() {
            return Some(Vec::new());
        }
        if matches!(self, Self::Avatar) {
            return parse_avatars(atoms, is_mileage);
        }
        if matches!(self, Self::WeaponAvatar) {
            return parse_weapon_avatars(atoms, is_mileage);
        }
        if matches!(self, Self::Item | Self::Visual)
            && atoms.get(6).and_then(Atom::text).is_none()
            && atoms.get(8).and_then(Atom::text).is_some()
        {
            return parse_modern_item(atoms, is_mileage);
        }
        if matches!(self, Self::Package)
            && atoms.get(5).and_then(Atom::text).is_none()
            && atoms.get(7).and_then(Atom::text).is_some()
        {
            return parse_modern_package(atoms, is_mileage);
        }
        let (before, allowed_after) = match self {
            Self::Sale => (6, &[3][..]),
            Self::Coin => (6, &[1, 2, 4, 5][..]),
            Self::Item => (6, &[2, 4, 5][..]),
            Self::Visual => (6, &[1, 2, 4, 5][..]),
            Self::Package => (5, &[4, 5, 6][..]),
            Self::PremiumPackage => (3, &[5][..]),
            Self::AvatarPack => (5, &[8][..]),
            Self::AvatarGacha => (1, &[3][..]),
            Self::Mileage => (5, &[1][..]),
            Self::Avatar | Self::WeaponAvatar => unreachable!(),
        };
        // The string slot is an independent anchor in compiled PVFs, which
        // discard line breaks and may wrap rows differently when decompiled.
        atoms.get(before)?.text()?;
        let ends = atoms
            .iter()
            .enumerate()
            .skip(before + 1)
            .filter(|(_, atom)| atom.text().is_some())
            .map(|(name, _)| name - before)
            .chain(std::iter::once(atoms.len()));
        let mut start = 0;
        let mut expected_after: Option<usize> = None;
        ends.map(|end| {
            let row = atoms.get(start..end)?;
            start = end;
            let after = row.len().checked_sub(before + 1)?;
            if !allowed_after.contains(&after) || *expected_after.get_or_insert(after) != after {
                return None;
            }
            self.product(row, before, after, is_mileage)
        })
        .collect()
    }

    fn product(
        self,
        row: &[Atom],
        before: usize,
        after: usize,
        is_mileage: bool,
    ) -> Option<CashProduct> {
        let name = row[before].text()?.to_owned();
        let tail = &row[before + 1..];
        if matches!(self, Self::Mileage) {
            let mut editable = fields(&row[..before], MILEAGE)?;
            editable.extend(fields(tail, &["限购组"])?);
            return Some(CashProduct {
                id: row[0].int()?,
                item: row[2].int()?,
                name,
                price: Some(row[4].int()?),
                fields: editable,
                extra: Vec::new(),
                atoms: row.first()?.span.start..row.last()?.span.end,
                caption: Some(row[before].span.clone()),
            });
        }
        if matches!(self, Self::AvatarGacha) {
            return Some(CashProduct {
                id: row[0].int()?,
                item: tail[0].int()?,
                name,
                price: None,
                fields: fields(&row[..1], &SALE[..1])?
                    .into_iter()
                    .chain(fields(tail, &["物品 ID", "期限代码", "抽取权重"])?)
                    .collect(),
                extra: Vec::new(),
                atoms: row.first()?.span.start..row.last()?.span.end,
                caption: None,
            });
        }
        let head = match self {
            Self::PremiumPackage => {
                if is_mileage {
                    MILEAGE_WEAPON_AVATAR
                } else {
                    WEAPON_AVATAR
                }
            }
            Self::Package | Self::AvatarPack => {
                if is_mileage {
                    MILEAGE_PACKAGE
                } else {
                    PACKAGE
                }
            }
            _ => {
                if is_mileage {
                    MILEAGE_SALE
                } else {
                    SALE
                }
            }
        };
        let mut editable = fields(&row[..before], head)?;
        let labels: &[&str] = match (self, after) {
            (Self::Coin, 1) => &["限购组"],
            (Self::Visual, 1) => &["推广标记"],
            (
                Self::Sale
                | Self::Coin
                | Self::Item
                | Self::Visual
                | Self::Package
                | Self::AvatarPack
                | Self::PremiumPackage,
                _,
            ) => &["推广标记", "限购组"],
            _ => return None,
        };
        editable.extend(fields(tail.get(..labels.len())?, labels)?);
        let extra = tail[labels.len()..]
            .iter()
            .map(|atom| {
                atom.int()
                    .map(|n| n.to_string())
                    .or_else(|| NumberField::number(String::new(), atom).map(|f| f.value))
            })
            .collect::<Option<_>>()?;
        let price = match self {
            Self::PremiumPackage => row[2].int(),
            Self::Package | Self::AvatarPack => {
                if is_mileage {
                    row[3].int()
                } else {
                    row[4].int()
                }
            }
            _ => {
                if is_mileage {
                    row[4].int()
                } else {
                    row[5].int()
                }
            }
        };
        Some(CashProduct {
            id: row[0].int()?,
            item: row[1].int()?,
            name,
            price,
            fields: editable,
            extra,
            atoms: row.first()?.span.start..row.last()?.span.end,
            caption: Some(row[before].span.clone()),
        })
    }
}

fn parse_weapon_avatars(atoms: &[Atom], is_mileage: bool) -> Option<Vec<CashProduct>> {
    let (rows, remainder) = atoms.as_chunks::<9>();
    if !remainder.is_empty() {
        return None;
    }
    let head = if is_mileage {
        MILEAGE_WEAPON_AVATAR
    } else {
        WEAPON_AVATAR
    };
    rows.iter()
        .map(|row| {
            let [id, item, price, rest @ ..] = row;
            let (id, item, price) = (id.int()?, item.int()?, price.int()?);
            if id <= 0 || item <= 0 || price < 0 || rest.iter().any(|atom| atom.int().is_none()) {
                return None;
            }
            Some(CashProduct {
                id,
                item,
                name: String::new(),
                price: Some(price),
                fields: fields(&row[..3], head)?,
                extra: rest.iter().map(Atom::label).collect(),
                atoms: row.first()?.span.start..row.last()?.span.end,
                caption: None,
            })
        })
        .collect()
}

fn parse_modern_item(atoms: &[Atom], is_mileage: bool) -> Option<Vec<CashProduct>> {
    // Modern CeraShop item row (14 atoms):
    // 6 SALE ints + 2 extra ints + name string + 2 ints (promo, limit) + orig_price + date string + trailing int.
    let (rows, remainder) = atoms.as_chunks::<14>();
    if !remainder.is_empty() {
        return None;
    }
    let head = if is_mileage { MILEAGE_SALE } else { SALE };
    rows.iter()
        .map(|row| {
            if !row[..8].iter().all(|a| a.int().is_some())
                || !row[9..12].iter().all(|a| a.int().is_some())
                || row[13].int().is_none()
            {
                return None;
            }
            let name = row[8].text()?.to_owned();
            let date = row[12].text()?;
            let mut editable = fields(&row[..6], head)?;
            editable.extend(fields(&row[9..11], &["推广标记", "限购组"])?);
            let extra = vec![
                row[6].label(),
                row[7].label(),
                row[11].label(),
                date.to_owned(),
                row[13].label(),
            ];
            Some(CashProduct {
                id: row[0].int()?,
                item: row[1].int()?,
                name,
                price: if is_mileage {
                    row[4].int()
                } else {
                    row[5].int()
                },
                fields: editable,
                extra,
                atoms: row.first()?.span.start..row.last()?.span.end,
                caption: Some(row[8].span.clone()),
            })
        })
        .collect()
}

fn parse_modern_package(atoms: &[Atom], is_mileage: bool) -> Option<Vec<CashProduct>> {
    // Modern CeraShop package row (13 atoms):
    // 5 PACKAGE ints + 2 extra ints + name string + 4 ints (promo, limit, ...) + trailing string.
    let (rows, remainder) = atoms.as_chunks::<13>();
    if !remainder.is_empty() {
        return None;
    }
    let head = if is_mileage { MILEAGE_PACKAGE } else { PACKAGE };
    rows.iter()
        .map(|row| {
            if !row[..7].iter().all(|a| a.int().is_some())
                || !row[8..12].iter().all(|a| a.int().is_some())
            {
                return None;
            }
            let name = row[7].text()?.to_owned();
            let tag = row[12].text()?;
            let mut editable = fields(&row[..5], head)?;
            editable.extend(fields(&row[8..10], &["推广标记", "限购组"])?);
            let extra = vec![
                row[5].label(),
                row[6].label(),
                row[10].label(),
                row[11].label(),
                tag.to_owned(),
            ];
            Some(CashProduct {
                id: row[0].int()?,
                item: row[1].int()?,
                name,
                price: if is_mileage {
                    row[3].int()
                } else {
                    row[4].int()
                },
                fields: editable,
                extra,
                atoms: row.first()?.span.start..row.last()?.span.end,
                caption: Some(row[7].span.clone()),
            })
        })
        .collect()
}

fn parse_avatars(atoms: &[Atom], is_mileage: bool) -> Option<Vec<CashProduct>> {
    let priced_head = if is_mileage {
        MILEAGE_PRICED_AVATAR
    } else {
        PRICED_AVATAR
    };
    let price_col = if is_mileage { 4 } else { 5 };
    // Modern CeraShop avatar rows include a trailing string token:
    // - 12 ints + 1 string (stride 13, `[avatar]` in CeraShop / MileageShop)
    // - 13 ints + 1 string (stride 14, `[dont trade avatar]` in CeraShop)
    if atoms.iter().any(|a| a.text().is_some()) {
        let mut candidates = [13usize, 14].into_iter().filter(|&width| {
            let rows = atoms.chunks_exact(width);
            rows.remainder().is_empty()
                && rows.into_iter().all(|row| {
                    row[..width - 1].iter().all(|a| a.int().is_some())
                        && row[width - 1].text().is_some()
                        && row[0].int().is_some_and(|n| n >= -1)
                        && row[1].int().is_some_and(|n| n > 0)
                        && row[2].int().is_some_and(|n| (0..=4).contains(&n))
                        && row[3].int().is_some_and(|n| n >= 0)
                        && row[4].int().is_some_and(|n| n >= 0)
                        && row[5].int().is_some_and(|n| n >= 0)
                })
        });
        let width = candidates.next()?;
        if candidates.next().is_some() {
            return None;
        }
        return atoms
            .chunks_exact(width)
            .map(|row| {
                Some(CashProduct {
                    id: row[0].int()?,
                    item: row[1].int()?,
                    name: String::new(),
                    price: row[price_col].int(),
                    fields: fields(&row[..6], priced_head)?,
                    extra: row[6..width].iter().map(Atom::label).collect(),
                    atoms: row.first()?.span.start..row.last()?.span.end,
                    caption: None,
                })
            })
            .collect();
    }

    // All-integer avatar tables:
    // - Classic 6 or 7 ints: `id, item, period, promo, limit, age [, extra]`
    // - Modern CN 9 ints:
    //   `id, item, period, gold, medal, cera, promo, limit, age`
    // The duration & price columns identify the layout when multiple widths divide
    // the stream. Require exactly one valid interpretation before exposing edits.
    let mut candidates = [6usize, 7, 9].into_iter().filter(|&width| {
        let rows = atoms.chunks_exact(width);
        rows.remainder().is_empty()
            && rows.into_iter().all(|row| {
                if !row.iter().all(|a| a.int().is_some())
                    || !row[0].int().is_some_and(|n| n >= -1)
                    || !row[1].int().is_some_and(|n| n > 0)
                    || !row[2].int().is_some_and(|n| (0..=4).contains(&n))
                {
                    return false;
                }
                if width == 9 {
                    row[3].int().is_some_and(|n| n >= 0)
                        && row[4].int().is_some_and(|n| n >= 0)
                        && row[5].int().is_some_and(|n| n >= 0)
                        && row[6].int().is_some_and(|n| n >= -1)
                        && row[7].int().is_some_and(|n| n >= -1)
                        && row[8].int().is_some_and(|n| (-150..=150).contains(&n))
                } else {
                    row[5].int().is_some_and(|n| (-150..=150).contains(&n))
                }
            })
    });
    let width = candidates.next()?;
    if candidates.next().is_some() {
        return None;
    }
    atoms
        .chunks_exact(width)
        .map(|row| {
            if width == 9 {
                let mut editable = fields(&row[..6], priced_head)?;
                editable.extend(fields(&row[6..9], PRICED_AVATAR_CN_TAIL)?);
                Some(CashProduct {
                    id: row[0].int()?,
                    item: row[1].int()?,
                    name: String::new(),
                    price: row[price_col].int(),
                    fields: editable,
                    extra: Vec::new(),
                    atoms: row.first()?.span.start..row.last()?.span.end,
                    caption: None,
                })
            } else {
                Some(CashProduct {
                    id: row[0].int()?,
                    item: row[1].int()?,
                    name: String::new(),
                    price: None,
                    fields: fields(&row[..6], AVATAR)?,
                    extra: row[6..].iter().map(Atom::label).collect(),
                    atoms: row.first()?.span.start..row.last()?.span.end,
                    caption: None,
                })
            }
        })
        .collect()
}

fn fields(atoms: &[Atom], labels: &[&str]) -> Option<Vec<NumberField>> {
    atoms
        .iter()
        .zip(labels)
        .map(|(atom, &label)| {
            let min = match label {
                "年龄限制" => -150,
                "物品 ID" => 1,
                "金币价格" | "奖牌价格" | "点券价格" | "里程价格" | "期限代码" => {
                    0
                }
                _ => -1,
            };
            let max = match label {
                "期限代码" => 4,
                "年龄限制" => 150,
                _ => i32::MAX,
            };
            NumberField::int(label, atom, min, max)
        })
        .collect()
}

pub(super) fn read(
    script: &Script,
    format: CashShopFormat,
    is_mileage: bool,
    end: usize,
) -> Result<CashShop, String> {
    let mut sections = Vec::new();
    let mut metadata = Vec::new();
    let mut rules = Vec::new();
    let mut reserved_ids = HashSet::new();
    let mut group = None;
    for section in &script.sections {
        let atoms = script.data(section);
        if section.name == "item group index" {
            group = atoms.first().and_then(Atom::int);
        }
        let tag = match section.name.as_str() {
            "아바타" => "avatar",
            "코인" => "coin",
            "아이템" => "item",
            name => name,
        };
        if let Some(layout) = Layout::for_tag(tag, format) {
            let products = layout.parse(atoms, is_mileage);
            if let Some(rows) = &products {
                reserved_ids.extend(rows.iter().map(|row| row.id));
            }
            sections.push(CashSection {
                tag: tag.to_owned(),
                group,
                products,
                insert_at: atoms
                    .last()
                    .map_or(script.atoms[section.tag].span.end, |atom| atom.span.end),
            });
        } else if !metadata.contains(&section.name) {
            metadata.push(section.name.clone());
        }
        let kind = match section.name.as_str() {
            "cart disallowance" => CashRuleKind::Cart,
            "gift disallowance" => CashRuleKind::Gift,
            "gift only"
            | "not stackable buy"
            | "push cart limit"
            | "immediately adaptive product" => {
                reserved_ids.extend(atoms.iter().filter_map(Atom::int));
                continue;
            }
            _ => continue,
        };
        if let Some(mut ids) = atoms
            .iter()
            .map(|atom| Some((atom.int()?, atom.span.clone())))
            .collect::<Option<Vec<_>>>()
        {
            // The inspector queries membership every frame. Keep the original
            // spans for removals, including repeated IDs in unsorted rules.
            ids.sort_unstable_by_key(|(id, _)| *id);
            reserved_ids.extend(ids.iter().map(|(id, _)| *id));
            let insert_at = script.atoms.get(section.direct.end).map_or(end, |atom| {
                atom.span.start - usize::from(script.text.is_none())
            });
            rules.push(CashRule {
                kind,
                ids,
                insert_at,
            });
        }
    }
    if sections.is_empty() && metadata.is_empty() && !script.atoms.is_empty() {
        return Err("商城脚本没有可识别的标签".into());
    }
    Ok(CashShop {
        format,
        sections,
        metadata,
        rules,
        buttons: read_buttons(script),
        reserved_ids,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::{
        archive::{classic::ClassicPack, crypto::CLASSIC_XOR_KEY},
        game_data::View,
        text::TextEncoding,
    };

    const PATH: &str = "etc/newcashshop.etc";

    fn catalog(second_id: i32) -> (Source, Document) {
        let text = format!(
            "[avatar]\n10 101 1 0 0 -1\n{second_id} 102 1 0 0 -1\n\
             [gift disallowance]\n30 10 20 10\n[/gift disallowance]\n"
        );
        let source = Source::Classic(ClassicPack::from_memory_files(
            b"catalog".to_vec(),
            1,
            CLASSIC_XOR_KEY,
            TextEncoding::UTF8,
            &[(PATH, text.as_bytes())],
        ));
        let doc = Document::load(&source, PATH, View::CashShop).unwrap();
        (source, doc)
    }

    #[test]
    fn cash_form_rejects_foreign_fields_and_ambiguous_rules_before_writing() {
        let (source, doc) = catalog(11);
        let Detail::CashShop(shop) = &doc.detail else {
            unreachable!()
        };
        let rows = shop.sections[0].products.as_ref().unwrap();
        let unblock = [(CashRuleKind::Gift, false)];
        for field in [&rows[0].fields[0], &rows[0].fields[1], &rows[1].fields[2]] {
            assert!(
                doc.encode_cash_form(&source, 0, 0, &[(field, "3")], &unblock)
                    .is_err()
            );
        }
        let edits = [(&rows[0].fields[2], "3")];
        assert!(
            doc.encode_cash_form(&source, 0, 0, &edits, &[unblock[0]; 2])
                .is_err()
        );
        let bytes = doc
            .encode_cash_form(&source, 0, 0, &edits, &unblock)
            .unwrap();
        let parsed = doc.reparse_cash(&source, shop, &bytes).unwrap();
        let updated = parsed.sections[0].products.as_ref().unwrap();
        assert_eq!(updated[0].fields[2].value, "3");
        assert_eq!(updated[1].fields[2].value, "1");
        assert!(!parsed.rules[0].blocks(10));
        assert!(parsed.rules[0].blocks(20));
        assert!(parsed.rules[0].blocks(30));

        let (source, doc) = catalog(10);
        let Detail::CashShop(shop) = &doc.detail else {
            unreachable!()
        };
        let field = &shop.sections[0].products.as_ref().unwrap()[0].fields[2];
        assert!(
            doc.encode_cash_form(&source, 0, 0, &[(field, "3")], &unblock)
                .is_err()
        );
        assert!(
            doc.encode_cash_form(&source, 0, 0, &[(field, "3")], &[])
                .is_ok()
        );
    }

    #[test]
    fn recognizes_and_parses_modern_cerashop_and_mileageshop_catalogs() {
        for ok in [
            "etc/newcashshop.etc",
            "etc/cerashop.etc",
            "etc/(r)cerashop.etc",
            "etc/(f)cerashop.etc",
            "etc/(r)cerashop_first.etc",
            "etc/(r)cerashop_devtest.etc",
            "etc/eventcharacter/cerashop.etc",
            "etc/mileageshop.etc",
            "etc/mileageshop_chn.etc",
        ] {
            assert!(is_catalog(ok), "expected catalog: {ok}");
        }
        for skip in [
            "etc/chn_cerashophidelist.etc",
            "etc/chn_cerashop_multibonus.etc",
            "etc/chn_mileageshopmission.etc",
            "etc/cerashopoption.cos",
        ] {
            assert!(!is_catalog(skip), "unexpected catalog: {skip}");
        }

        // Modern 2024 DFO `(r)cerashop.etc` format (14-atom avatar/item, 13-atom package).
        let dfo_text = "\
#PVF_File
[dont trade avatar]
\t3107733\t515540507\t4\t0\t0\t120\t0\t0\t0\t0\t-1\t-1\t-1\t``
[/dont trade avatar]
[avatar dye]
\t3000819\t2660674\t1\t300000\t0\t0\t0\t0\t`Avatar Dye Remover`\t0\t0\t-1\t``\t-1
[/avatar dye]
[item event]
\t3400257\t590713934\t1\t10000\t0\t0\t0\t0\t`Event Stone`\t2\t0\t-1\t``\t-1
[/item event]
[package related]
\t3400263\t590713920\t1\t0\t0\t2280\t0\t0\t`Gothic Package`\t1\t0\t-1\t`20241105`\t-1
[/package related]
[package]
\t3400245\t590713421\t0\t0\t599\t0\t0\t`Hot Summer Box`\t90\t0\t-1\t-1\t``
[/package]
";
        let dfo_path = "etc/(r)cerashop.etc";
        let source = Source::Classic(ClassicPack::from_memory_files(
            b"dfo".to_vec(),
            1,
            CLASSIC_XOR_KEY,
            TextEncoding::UTF8,
            &[(dfo_path, dfo_text.as_bytes())],
        ));
        let doc = Document::load(&source, dfo_path, View::CashShop).expect("load dfo cerashop");
        let Detail::CashShop(shop) = &doc.detail else {
            unreachable!()
        };
        assert_eq!(shop.format, CashShopFormat::Catalog);
        assert_eq!(shop.sections.len(), 5);
        for section in &shop.sections {
            let rows = section
                .products
                .as_ref()
                .unwrap_or_else(|| panic!("section {} failed to parse", section.tag));
            assert_eq!(rows.len(), 1, "section {}", section.tag);
        }
        assert_eq!(
            shop.sections[0].products.as_ref().unwrap()[0].price,
            Some(120)
        );
        assert_eq!(
            shop.sections[3].products.as_ref().unwrap()[0].price,
            Some(2280)
        );
        assert_eq!(
            shop.sections[4].products.as_ref().unwrap()[0].price,
            Some(599)
        );

        // 110CN `(r)cerashop.etc` format (9-int priced avatar, 9-atom item, 11-atom package).
        let cn_text = "\
#PVF_File
[avatar]
\t120000\t39032\t1\t0\t0\t300\t0\t0\t-1
\t120001\t39032\t2\t0\t0\t660\t0\t0\t-1
[/avatar]
[extend]
\t106742\t490715495\t1\t0\t0\t680\t`30天`\t0\t0
[/extend]
[season package]
\t106785\t490716108\t0\t0\t3888\t``\t100\t0\t-1\t-1\t255
[/season package]
";
        let cn_source = Source::Classic(ClassicPack::from_memory_files(
            b"cn".to_vec(),
            1,
            CLASSIC_XOR_KEY,
            TextEncoding::UTF8,
            &[(dfo_path, cn_text.as_bytes())],
        ));
        let cn_doc =
            Document::load(&cn_source, dfo_path, View::CashShop).expect("load cn cerashop");
        let Detail::CashShop(cn_shop) = &cn_doc.detail else {
            unreachable!()
        };
        assert_eq!(cn_shop.sections.len(), 3);
        let cn_avatars = cn_shop.sections[0].products.as_ref().expect("cn avatars");
        assert_eq!(cn_avatars.len(), 2);
        assert_eq!(cn_avatars[0].price, Some(300));
        assert_eq!(cn_avatars[1].price, Some(660));
        assert_eq!(
            cn_shop.sections[1].products.as_ref().unwrap()[0].price,
            Some(680)
        );
        assert_eq!(
            cn_shop.sections[2].products.as_ref().unwrap()[0].price,
            Some(3888)
        );
    }

    #[test]
    fn parses_110cn_cerashop_sections_buttons_and_mileageshop_prices() {
        let cera_path = "etc/(r)cerashop.etc";
        let cera_text = "\
#PVF_File
[shop button list and sequence]
\t`event`\t`mileage`\t`hotandnew`\t`package`\t`avatar`\t`item`\t`derivative`\t`exit`
[/shop button list and sequence]
[selectable character premium]
\t-1\t2681927\t-1\t7\t0\t2000\t`魔王之契约`\t0\t-1
\t100817\t2682205\t6\t7\t0\t200\t`自动修理`\t0\t-1
[/selectable character premium]
[visual]
\t100615\t2681313\t-1\t7\t0\t300\t`名称装饰卡 - 花丛 (7天)`\t0
[/visual]
[privilege service]
[/privilege service]
[charac premium package]
\t103156\t10007846\t3880\t`30天`\t0\t0\t1\t30\t100614
[/charac premium package]
";
        let mileage_path = "etc/mileageshop.etc";
        let mileage_text = "\
#PVF_File
[push cart limit]
\t4362262\t4362263
[/push cart limit]
[item]
\t4366150\t10360956\t1\t0\t1500\t0\t0\t0\t`[积] 物品`\t2\t0\t-1\t``\t-1
[/item]
";
        let source = Source::Classic(ClassicPack::from_memory_files(
            b"cn110".to_vec(),
            1,
            CLASSIC_XOR_KEY,
            TextEncoding::UTF8,
            &[
                (cera_path, cera_text.as_bytes()),
                (mileage_path, mileage_text.as_bytes()),
            ],
        ));
        let cera_doc = Document::load(&source, cera_path, View::CashShop).expect("load 110cn cera");
        let Detail::CashShop(cera) = &cera_doc.detail else {
            unreachable!()
        };
        assert_eq!(cera.sections.len(), 4);
        let sel = cera.sections[0].products.as_ref().expect("selectable");
        assert_eq!(sel.len(), 2);
        assert_eq!(sel[0].id, -1);
        assert_eq!(sel[0].price, Some(2000));
        assert_eq!(sel[1].price, Some(200));
        let visual = cera.sections[1].products.as_ref().expect("visual");
        assert_eq!(visual.len(), 1);
        assert_eq!(visual[0].price, Some(300));
        let priv_svc = cera.sections[2].products.as_ref().expect("privilege");
        assert!(priv_svc.is_empty());
        let prem_pkg = cera.sections[3].products.as_ref().expect("premium pkg");
        assert_eq!(prem_pkg.len(), 1);
        assert_eq!(prem_pkg[0].price, Some(3880));
        assert_eq!(prem_pkg[0].extra, vec!["1", "30", "100614"]);
        assert!(
            cera.buttons
                .as_ref()
                .unwrap()
                .order
                .contains(&"derivative".to_owned())
        );
        let reordered = vec!["event".into(), "derivative".into(), "exit".into()];
        assert!(
            cera_doc
                .encode_cash(&source, &CashEdit::Buttons(reordered))
                .is_ok()
        );

        let m_doc =
            Document::load(&source, mileage_path, View::CashShop).expect("load 110cn mileage");
        let Detail::CashShop(m_shop) = &m_doc.detail else {
            unreachable!()
        };
        assert!(!m_shop.listing_id_available(4362262));
        let m_items = m_shop.sections[0].products.as_ref().expect("mileage items");
        assert_eq!(m_items.len(), 1);
        assert_eq!(m_items[0].price, Some(1500));
        assert_eq!(m_items[0].price_unit(), "里程");
    }

    #[test]
    fn avatar_13_col_schedule_stays_in_extra_without_overwriting_name() {
        let script = concat!(
            "#PVF_File\n",
            "[avatar]\n",
            "\t1001\t2002\t1\t0\t0\t1500\t1\t0\t0\t0\t0\t0\t`2025-01-01 00:00:00`\n",
            "[/avatar]\n",
        );
        let source = Source::Classic(ClassicPack::from_memory_files(
            b"Script/".to_vec(),
            1,
            CLASSIC_XOR_KEY,
            TextEncoding::UTF8,
            &[("etc/newcashshop.etc", script.as_bytes())],
        ));
        let doc = Document::load(&source, "etc/newcashshop.etc", View::CashShop).unwrap();
        let Detail::CashShop(shop) = &doc.detail else {
            unreachable!()
        };
        let avatars = shop.sections[0].products.as_ref().unwrap();
        assert_eq!(avatars.len(), 1);
        assert!(avatars[0].name.is_empty());
        assert!(avatars[0].caption.is_none());
        assert_eq!(
            avatars[0].extra.last().map(String::as_str),
            Some("2025-01-01 00:00:00")
        );
    }
}

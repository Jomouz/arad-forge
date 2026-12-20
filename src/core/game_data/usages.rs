// SPDX-License-Identifier: GPL-3.0-only
use super::*;
use std::collections::BTreeSet;

#[derive(Default)]
pub(crate) struct Usages {
    pub rows: BTreeMap<i32, Vec<Hit>>,
    pub skipped: usize,
}

pub(crate) struct Hit {
    pub role: &'static str,
    pub path: std::sync::Arc<str>,
    pub view: Option<View>,
    pub title: Option<std::sync::Arc<str>>,
}

pub(crate) type ScanResult = Option<(Option<std::sync::Arc<str>>, BTreeSet<(i32, &'static str)>)>;

impl Usages {
    #[cfg(test)]
    pub fn scan_file(source: &Source, path: &str, view: Option<View>) -> ScanResult {
        if !source
            .entry_size(path)
            .is_some_and(|n| n <= 16 * 1024 * 1024)
        {
            return None;
        }
        let raw = source.read_file(path);
        Self::scan_bytes(source, path, view, &raw, None)
    }

    pub fn scan_bytes(
        source: &Source,
        path: &str,
        view: Option<View>,
        raw: &[u8],
        nkpi_type: Option<i32>,
    ) -> ScanResult {
        if raw.len() > 16 * 1024 * 1024 {
            return None;
        }
        let mut hits = BTreeSet::new();
        let mut title: Option<std::sync::Arc<str>> = None;
        if matches!(view, None | Some(View::Item)) {
            let s = Script::parse_with_type(source, path, raw, nkpi_type)?;
            let mob = view.is_none();
            if mob {
                let n = name(&s, path, &["name"]);
                if !n.is_empty() {
                    title = Some(n.into());
                }
            }
            for sec in &s.sections {
                let atoms = s.data(sec);
                match (mob, sec.name.as_str()) {
                    (true, "item") => {
                        if atoms.len().is_multiple_of(2) && atoms.iter().all(|v| v.int().is_some())
                        {
                            hits.extend(
                                atoms
                                    .as_chunks::<2>()
                                    .0
                                    .iter()
                                    .map(|r| (r[0].int().unwrap(), "怪物掉落")),
                            );
                        }
                    }
                    (true, "common champion drop item") => {
                        if atoms.len().is_multiple_of(2) && atoms.iter().all(|v| v.int().is_some())
                        {
                            hits.extend(
                                atoms
                                    .as_chunks::<2>()
                                    .0
                                    .iter()
                                    .map(|r| (r[0].int().unwrap(), "精英怪掉落")),
                            );
                        }
                    }
                    (true, "specific gen rate item") => {
                        if !atoms.is_empty() && atoms.iter().all(|v| v.int().is_some()) {
                            if atoms.len().is_multiple_of(3) {
                                hits.extend(
                                    atoms
                                        .as_chunks::<3>()
                                        .0
                                        .iter()
                                        .map(|r| (r[0].int().unwrap(), "特定掉落")),
                                );
                            } else if atoms.len().is_multiple_of(2) {
                                hits.extend(
                                    atoms
                                        .as_chunks::<2>()
                                        .0
                                        .iter()
                                        .map(|r| (r[0].int().unwrap(), "特定掉落")),
                                );
                            }
                        }
                    }
                    (true, "independent drop") => {
                        if !atoms.is_empty()
                            && atoms.len().is_multiple_of(14)
                            && atoms.iter().all(|v| v.int().is_some())
                        {
                            hits.extend(
                                atoms
                                    .as_chunks::<14>()
                                    .0
                                    .iter()
                                    .map(|r| (r[0].int().unwrap(), "独立掉落")),
                            );
                        }
                        for child in s.children(sec) {
                            if child.name == "list" {
                                let list = s.data(child);
                                if list.len().is_multiple_of(2)
                                    && list.iter().all(|v| v.int().is_some())
                                {
                                    hits.extend(
                                        list.as_chunks::<2>()
                                            .0
                                            .iter()
                                            .map(|r| (r[0].int().unwrap(), "独立掉落")),
                                    );
                                }
                            }
                        }
                    }
                    (false, "need material")
                        if atoms.len().is_multiple_of(2)
                            && atoms.iter().all(|v| v.int().is_some()) =>
                    {
                        hits.extend(
                            atoms
                                .as_chunks::<2>()
                                .0
                                .iter()
                                .map(|r| (r[0].int().unwrap(), "兑换材料")),
                        );
                    }
                    _ => {}
                }
            }
            if !mob {
                if let Some(pool) = item::extract_prize_pool(&s) {
                    hits.extend(pool.prizes.into_iter().map(|(id, _, _)| (id, "奖池")));
                    if let Some((id, _)) = pool.fallback {
                        hits.insert((id, "保底奖励"));
                    }
                }
                if let Some(pkg) = item::extract_package(&s) {
                    hits.extend(pkg.guaranteed.into_iter().map(|(id, _)| (id, "礼包内容")));
                    hits.extend(pkg.selections.into_iter().map(|(id, _)| (id, "礼包可选")));
                    for cat in pkg.categories {
                        hits.extend(cat.items.into_iter().map(|(id, _)| (id, "自选礼盒")));
                    }
                }
                if let Some(recipe) = item::extract_recipe(&s, ItemKind::from_path(path)) {
                    hits.extend(recipe.materials.into_iter().map(|(id, _)| (id, "制作材料")));
                    hits.extend(
                        recipe
                            .bead_materials
                            .into_iter()
                            .map(|(id, _)| (id, "宝珠材料")),
                    );
                    hits.extend(recipe.products.into_iter().map(|(id, _)| (id, "制作产物")));
                }
                for sec in s.all("consume item") {
                    if s.parent(sec).is_none() {
                        for pair in s.data(sec).as_chunks::<2>().0 {
                            if let Some(id) = pair[0].int() {
                                hits.insert((id, "使用消耗"));
                            }
                        }
                    }
                }
                if let Some(card_id) = s
                    .field("monster card id")
                    .first()
                    .or_else(|| s.field("monster card item index").first())
                    .and_then(Atom::int)
                    .filter(|&id| id > 0)
                {
                    hits.insert((card_id, "对应宝珠"));
                }
                for tag in ["target item id", "bead limited usable item"] {
                    for atom in s.field(tag) {
                        if let Some(id) = atom.int().filter(|&id| id > 0) {
                            hits.insert((id, "限定宝珠"));
                        }
                    }
                }
                if let Some(sec) = s.first("emancipate") {
                    for child in s.children(sec) {
                        let role = match child.name.as_str() {
                            "input" => "解封材料",
                            "output" => "解封产物",
                            _ => continue,
                        };
                        for pair in s.data(child).as_chunks::<2>().0 {
                            if let Some(id) = pair[0].int() {
                                hits.insert((id, role));
                            }
                        }
                    }
                }
            }
        } else if let Some(kind) = view {
            let doc = Document::load_readonly_bytes(source, path, raw, kind, nkpi_type).ok()?;
            match doc.detail {
                Detail::Quest(q) => hits.extend(q.items),
                Detail::Shop(shop) => {
                    for tab in shop.tabs {
                        hits.extend(tab.slots.into_iter().map(|(id, _)| (id, "NPC 商店")));
                    }
                }
                Detail::CashShop(shop) => {
                    for section in shop.sections {
                        if let Some(products) = section.products {
                            hits.extend(products.into_iter().map(|p| (p.item, "商城")));
                        }
                    }
                }
                Detail::Drops(table) => {
                    for band in table.bands {
                        hits.extend(band.items.into_iter().map(|(id, _)| (id, "世界掉落")));
                    }
                }
                _ => return Some((None, hits)),
            }
        }
        Some((title, hits))
    }

    pub fn merge_file(&mut self, path: &str, view: Option<View>, result: ScanResult) {
        let Some((title, hits)) = result else {
            self.skipped += 1;
            return;
        };
        if hits.is_empty() {
            return;
        }
        let path: std::sync::Arc<str> = path.into();
        for (id, role) in hits {
            if id > 0 {
                self.rows.entry(id).or_default().push(Hit {
                    path: path.clone(),
                    role,
                    view,
                    title: title.clone(),
                });
            }
        }
    }

    #[cfg(test)]
    pub fn scan(&mut self, source: &Source, path: &str, view: Option<View>) {
        let result = Self::scan_file(source, path, view);
        self.merge_file(path, view, result);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::{
        archive::{classic::ClassicPack, crypto::CLASSIC_XOR_KEY},
        text::TextEncoding,
    };

    #[test]
    fn scans_mob_independent_drops_and_bead_recipes() {
        let source = Source::Classic(ClassicPack::from_memory_files(
            b"usages-test".to_vec(),
            1,
            CLASSIC_XOR_KEY,
            TextEncoding::UTF8,
            &[
                (
                    "monster/boss.mob",
                    concat!(
                        "[name] `机械牛`\n",
                        "[common champion drop item]\n2006 100\n[/common champion drop item]\n",
                        "[independent drop]\n",
                        "2003 0 0 0 0 0 0 0 0 0 0 0 0 0\n",
                        "[list]\n2005 50\n[/list]\n",
                        "[/independent drop]\n",
                    )
                    .as_bytes(),
                ),
                (
                    "stackable/rcp_bead.stk",
                    concat!(
                        "[name] `宝珠配方`\n[stackable type] `[recipe]` 1\n",
                        "[input item]\n2006 2\n[/input item]\n",
                        "[bead item]\n2007 3\n[/bead item]\n",
                        "[output item]\n2005 1\n[/output item]\n",
                    )
                    .as_bytes(),
                ),
                (
                    "stackable/auto_bead.stk",
                    concat!(
                        "[name] `自动宝珠`\n[stackable type] `[auto enchant]` 0\n",
                        "[monster card id] 2003\n",
                        "[target item id] 1001\n",
                    )
                    .as_bytes(),
                ),
            ],
        ));

        let mut usages = Usages::default();
        usages.scan(&source, "monster/boss.mob", None);
        usages.scan(&source, "stackable/rcp_bead.stk", Some(View::Item));
        usages.scan(&source, "stackable/auto_bead.stk", Some(View::Item));

        assert!(
            usages.rows[&2006]
                .iter()
                .any(|h| h.role == "精英怪掉落" && h.title.as_deref() == Some("机械牛"))
        );
        assert!(
            usages.rows[&2003]
                .iter()
                .any(|h| h.role == "独立掉落" && h.title.as_deref() == Some("机械牛"))
        );
        assert!(usages.rows[&2005].iter().any(|h| h.role == "独立掉落"));
        assert!(usages.rows[&2007].iter().any(|h| h.role == "宝珠材料"));
        assert!(usages.rows[&1001].iter().any(|h| h.role == "限定宝珠"));
    }
}

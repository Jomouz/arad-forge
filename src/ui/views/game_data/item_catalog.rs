// SPDX-License-Identifier: GPL-3.0-only
//! Multi-axis filtering and facet counts for the Item Codex backed directly by `GameIndex`'s
//! packed columnar item summaries (zero duplicate scans or summary copies).

use std::collections::BTreeMap;

use cpui::{IconName, Ui};

use crate::core::game_data::{
    GameIndex, ItemKind, JOB_OPTIONS, PART_OPTIONS, SUBTYPE_OPTIONS, item::PackedItemSummary,
    part_label, rarity_name, subtype_label,
};
use crate::service::WorkspaceSession;

#[derive(Clone, Default, PartialEq, Eq)]
pub(super) struct ItemFilter {
    pub kind: Option<ItemKind>,
    pub part: Option<&'static str>,
    pub subtype: Option<&'static str>,
    pub job_bit: u32,
    pub rarity: Option<i32>,
    pub min_level: String,
    pub max_level: String,
    /// 0 = all, 1 = listed only, 2 = unlisted only
    pub visibility: usize,
}

impl ItemFilter {
    pub(super) fn is_default(&self) -> bool {
        self.kind.is_none()
            && self.part.is_none()
            && self.subtype.is_none()
            && self.job_bit == 0
            && self.rarity.is_none()
            && self.min_level.trim().is_empty()
            && self.max_level.trim().is_empty()
            && self.visibility == 0
    }

    pub(super) fn active_advanced_count(&self) -> usize {
        usize::from(self.part.is_some())
            + usize::from(self.subtype.is_some())
            + usize::from(self.job_bit != 0)
            + usize::from(self.rarity.is_some())
            + usize::from(!self.min_level.trim().is_empty() || !self.max_level.trim().is_empty())
            + usize::from(self.visibility != 0)
    }

    pub(super) fn reset(&mut self) {
        *self = Self::default();
    }

    /// Pre-parses string level bounds and encodes tag keys into dense `u8` codes once per query
    /// so filtering 200k+ items performs only branch-friendly integer comparisons.
    pub(super) fn prepare(&self) -> PreparedItemFilter {
        PreparedItemFilter {
            kind: self.kind.map(PackedItemSummary::kind_code),
            part: self.part.map(PackedItemSummary::part_code),
            subtype: self.subtype.map(PackedItemSummary::subtype_code),
            job_bit: self.job_bit,
            rarity: self.rarity,
            min_level: self.min_level.trim().parse::<i32>().ok(),
            max_level: self.max_level.trim().parse::<i32>().ok(),
            visibility: self.visibility,
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct PreparedItemFilter {
    kind: Option<u8>,
    part: Option<u8>,
    subtype: Option<u8>,
    job_bit: u32,
    rarity: Option<i32>,
    min_level: Option<i32>,
    max_level: Option<i32>,
    visibility: usize,
}

impl PreparedItemFilter {
    #[inline]
    pub(super) fn matches(self, index: &GameIndex, i: usize) -> bool {
        let entry = &index.items[i];
        match self.visibility {
            1 if !entry.listed => return false,
            2 if entry.listed => return false,
            _ => {}
        }
        let packed = index.item_summaries_packed();
        let row = match packed.get(i) {
            Some(&row) => row,
            None => PackedItemSummary::from_summary(index.item_summary(i)),
        };
        if let Some(kind) = self.kind
            && row.kind != kind
        {
            return false;
        }
        if let Some(part) = self.part
            && row.part != part
        {
            return false;
        }
        if let Some(sub) = self.subtype
            && row.subtype != sub
        {
            return false;
        }
        if self.job_bit != 0 && (row.job_mask & self.job_bit) == 0 {
            return false;
        }
        if let Some(rarity) = self.rarity
            && ((row.flags & 1) == 0 || row.rarity != rarity)
        {
            return false;
        }
        if self.min_level.is_some() || self.max_level.is_some() {
            let lv = if (row.flags & 2) != 0 { row.level } else { 0 };
            if let Some(min_lv) = self.min_level
                && lv < min_lv
            {
                return false;
            }
            if let Some(max_lv) = self.max_level
                && lv > max_lv
            {
                return false;
            }
        }
        true
    }
}

struct FacetCounts {
    kinds: Vec<(Option<ItemKind>, String)>,
    parts: Vec<(Option<&'static str>, String)>,
    subtypes: Vec<(Option<&'static str>, String)>,
    subtypes_by_part: BTreeMap<&'static str, Vec<(Option<&'static str>, String)>>,
    jobs: Vec<(u32, String)>,
    rarities: Vec<(Option<i32>, String)>,
}

impl Default for FacetCounts {
    fn default() -> Self {
        Self {
            kinds: default_kind_options(),
            parts: default_part_options(),
            subtypes: default_subtype_options(),
            subtypes_by_part: BTreeMap::new(),
            jobs: default_job_options(),
            rarities: default_rarity_options(),
        }
    }
}

#[derive(Default)]
pub(super) struct ItemCatalogState {
    pub show_advanced: bool,
    facets: FacetCounts,
    facets_ready: bool,
    revision: u64,
}

impl ItemCatalogState {
    pub(super) fn invalidate(&mut self) {
        let show_advanced = self.show_advanced;
        *self = Self {
            show_advanced,
            ..Self::default()
        };
    }

    pub(super) fn refresh_item(&mut self, index: &GameIndex, path: &str, revision: u64) {
        if !self.facets_ready {
            return;
        }
        if index.item_index_by_path(path).is_some() {
            self.facets = build_facets(index);
            self.revision = revision;
        }
    }

    pub(super) fn note_unrelated_revision(&mut self, revision: u64) {
        if self.facets_ready {
            self.revision = revision;
        }
    }

    pub(super) fn is_ready(&self) -> bool {
        self.facets_ready
    }

    /// Computes facet counts directly from `GameIndex`'s packed summaries on demand.
    pub(super) fn ensure_loaded(&mut self, session: &WorkspaceSession, index: &GameIndex) -> bool {
        let rev = session.history.revision();
        if self.revision != rev && self.facets_ready {
            self.invalidate();
        }
        if self.facets_ready || index.items.is_empty() {
            return false;
        }
        self.facets = build_facets(index);
        self.facets_ready = true;
        self.revision = rev;
        true
    }

    /// Render left-sidebar filter controls. Returns `true` if filter values changed.
    pub(super) fn render_controls(
        &mut self,
        ui: &mut Ui<'_>,
        index: &GameIndex,
        filter: &mut ItemFilter,
    ) -> bool {
        let before = filter.clone();
        ui.select(&mut filter.kind, &self.facets.kinds)
            .w_fill()
            .aria_label("物品类型");

        let adv_count = filter.active_advanced_count();
        ui.row()
            .w_fill()
            .items_center()
            .justify_between()
            .gap(4)
            .children(|ui| {
                let label = if adv_count > 0 {
                    format!("筛选条件 ({adv_count})")
                } else if self.show_advanced {
                    "收起筛选".into()
                } else {
                    "更多筛选".into()
                };
                if ui
                    .button(&label)
                    .icon(if self.show_advanced {
                        IconName::ChevronUp
                    } else {
                        IconName::ChevronDown
                    })
                    .small()
                    .ghost()
                    .clicked()
                {
                    self.show_advanced = !self.show_advanced;
                }
                if !filter.is_default()
                    && ui
                        .button("重置")
                        .icon(IconName::Close)
                        .small()
                        .ghost()
                        .tooltip("清空全部图鉴筛选条件")
                        .clicked()
                {
                    filter.reset();
                }
            });

        if self.show_advanced {
            let max_filter_h = (ui.window_size().1 * 0.22).clamp(96.0, 156.0);
            let facets = &self.facets;
            let meta_ready = self.facets_ready;
            let render_fields = |ui: &mut Ui<'_>| {
                ui.select(&mut filter.part, &facets.parts)
                    .w_fill()
                    .aria_label("装备部位");

                let subtypes: &[(Option<&'static str>, String)] = match filter.part {
                    Some(p) if meta_ready => {
                        facets.subtypes_by_part.get(p).map_or(&[], Vec::as_slice)
                    }
                    _ => &facets.subtypes,
                };
                if subtypes.len() > 1 {
                    if let Some(sel) = filter.subtype
                        && !subtypes.iter().any(|(k, _)| *k == Some(sel))
                    {
                        filter.subtype = None;
                    }
                    ui.select(&mut filter.subtype, subtypes)
                        .w_fill()
                        .aria_label("材质或武器类型");
                } else {
                    filter.subtype = None;
                }

                ui.select(&mut filter.job_bit, &facets.jobs)
                    .w_fill()
                    .aria_label("适用职业");

                ui.select(&mut filter.rarity, &facets.rarities)
                    .w_fill()
                    .aria_label("稀有度");

                ui.row().w_fill().items_center().gap(6).children(|ui| {
                    ui.column().w_fill().min_w(0).children(|ui| {
                        ui.text_input(&mut filter.min_level)
                            .w_fill()
                            .placeholder("最低等级")
                            .aria_label("最低等级");
                    });
                    ui.text("–").muted().text_sm();
                    ui.column().w_fill().min_w(0).children(|ui| {
                        ui.text_input(&mut filter.max_level)
                            .w_fill()
                            .placeholder("最高等级")
                            .aria_label("最高等级");
                    });
                });

                if index.has_unlisted_items {
                    ui.select(
                        &mut filter.visibility,
                        &[
                            (0, "全部启用状态"),
                            (1, "仅 lst 已启用"),
                            (2, "仅未启用条目"),
                        ],
                    )
                    .w_fill()
                    .aria_label("启用状态");
                }
            };
            if ui.window_size().1 < 740.0 || ui.theme().text_scale > 1.2 {
                ui.scroll()
                    .w_fill()
                    .max_h(max_filter_h)
                    .gap(6)
                    .scrollbar(cpui::Scrollbar::Auto)
                    .children(render_fields);
            } else {
                ui.column().w_fill().gap(6).children(render_fields);
            }
        }

        before != *filter
    }
}

fn default_kind_options() -> Vec<(Option<ItemKind>, String)> {
    let mut opts = vec![(None, "全部物品".into())];
    for kind in ItemKind::ALL {
        opts.push((Some(kind), kind.label().into()));
    }
    opts
}

fn default_part_options() -> Vec<(Option<&'static str>, String)> {
    let mut opts = vec![(None, "全部部位".into())];
    for &(k, v) in &PART_OPTIONS {
        opts.push((Some(k), v.into()));
    }
    opts
}

fn default_subtype_options() -> Vec<(Option<&'static str>, String)> {
    let mut opts = vec![(None, "全部材质 / 武器".into())];
    for &(k, v) in &SUBTYPE_OPTIONS {
        opts.push((Some(k), v.into()));
    }
    opts
}

fn default_job_options() -> Vec<(u32, String)> {
    let mut opts = vec![(0, "全部职业".into())];
    for &(bit, _, label) in &JOB_OPTIONS {
        opts.push((bit, label.into()));
    }
    opts
}

fn default_rarity_options() -> Vec<(Option<i32>, String)> {
    let mut opts = vec![(None, "全部稀有度".into())];
    for r in 0..=8 {
        opts.push((Some(r), format!("{r} · {}", rarity_name(r, false))));
    }
    opts
}

fn build_facets(index: &GameIndex) -> FacetCounts {
    let packed = index.item_summaries_packed();
    let total = packed.len();
    let mut kind_counts = [0usize; ItemKind::ALL.len()];
    let mut part_counts = [0usize; PART_OPTIONS.len()];
    let mut sub_counts = [0usize; SUBTYPE_OPTIONS.len()];
    let mut sub_by_part_counts: BTreeMap<usize, BTreeMap<usize, usize>> = BTreeMap::new();
    let mut rarity_counts: BTreeMap<i32, usize> = BTreeMap::new();
    let mut job_counts = [0usize; JOB_OPTIONS.len()];

    for row in packed {
        let kind_idx = row.kind as usize;
        if kind_idx < kind_counts.len() {
            kind_counts[kind_idx] += 1;
        }
        let part_idx = row.part as usize;
        if part_idx > 0 && part_idx <= PART_OPTIONS.len() {
            part_counts[part_idx - 1] += 1;
        }
        let sub_idx = row.subtype as usize;
        if sub_idx > 0 && sub_idx <= SUBTYPE_OPTIONS.len() {
            sub_counts[sub_idx - 1] += 1;
            if part_idx > 0 && part_idx <= PART_OPTIONS.len() {
                *sub_by_part_counts
                    .entry(part_idx - 1)
                    .or_default()
                    .entry(sub_idx - 1)
                    .or_default() += 1;
            }
        }
        if row.flags & 1 != 0 {
            *rarity_counts.entry(row.rarity).or_default() += 1;
        }
        let mask = row.job_mask;
        if mask != 0 {
            for (idx, &(bit, _, _)) in JOB_OPTIONS.iter().enumerate() {
                if (mask & bit) != 0 {
                    job_counts[idx] += 1;
                }
            }
        }
    }

    let mut kinds = vec![(None, format!("全部物品 ({total})"))];
    for (idx, &kind) in ItemKind::ALL.iter().enumerate() {
        let count = kind_counts[idx];
        if count > 0 {
            kinds.push((Some(kind), format!("{} ({count})", kind.label())));
        }
    }

    let mut parts = vec![(None, "全部部位".into())];
    for (idx, &(key, label)) in PART_OPTIONS.iter().enumerate() {
        let count = part_counts[idx];
        if count > 0 {
            parts.push((Some(key), format!("{label} ({count})")));
        }
    }

    let mut subtypes = vec![(None, "全部材质 / 武器".into())];
    for (idx, &(key, label)) in SUBTYPE_OPTIONS.iter().enumerate() {
        let count = sub_counts[idx];
        if count > 0 {
            subtypes.push((Some(key), format!("{label} ({count})")));
        }
    }

    let mut subtypes_by_part: BTreeMap<&'static str, Vec<(Option<&'static str>, String)>> =
        BTreeMap::new();
    for (part_idx, counts) in sub_by_part_counts {
        let part = PART_OPTIONS[part_idx].0;
        let title = match part {
            "weapon" => "全部武器类型",
            "coat" | "shoulder" | "pants" | "shoes" | "waist" => "全部护甲材质",
            p if !part_label(p).is_empty() => "全部子类",
            _ => "全部材质 / 武器",
        };
        let mut opts = vec![(None, title.into())];
        for (sub_idx, count) in counts {
            let key = SUBTYPE_OPTIONS[sub_idx].0;
            opts.push((Some(key), format!("{} ({count})", subtype_label(key))));
        }
        subtypes_by_part.insert(part, opts);
    }

    let mut jobs = vec![(0, "全部职业".into())];
    for (idx, &(bit, _, label)) in JOB_OPTIONS.iter().enumerate() {
        let count = job_counts[idx];
        if count > 0 {
            jobs.push((bit, format!("{label} ({count})")));
        }
    }

    let mut rarities = vec![(None, "全部稀有度".into())];
    for (r, count) in rarity_counts {
        rarities.push((
            Some(r),
            format!("{r} · {} ({count})", rarity_name(r, false)),
        ));
    }

    FacetCounts {
        kinds,
        parts,
        subtypes,
        subtypes_by_part,
        jobs,
        rarities,
    }
}

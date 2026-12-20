// SPDX-License-Identifier: GPL-3.0-only
//! Idle pose only. Derive the frame, sprite root and job prefix from the
//! actual motion; do not substitute an arbitrary IMG for an unknown template.
use std::collections::HashSet;

use super::{
    Icon, Script,
    appearance::{first_frame, read_small},
};
use crate::core::{
    archive::Source,
    media::{ImagePackLibrary, RgbaSurface, RgbaSurfaceMut, blit_rgba},
    script::paths::resolve_ref,
};

#[derive(Debug)]
pub struct Outfit {
    layers: Vec<(i32, Icon)>,
}

pub struct OutfitImage {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
    pub layers: usize,
    pub expected: usize,
}

fn normalize_animation_job(raw: &str) -> Option<String> {
    let trimmed = raw.trim().trim_matches(['[', ']', '`']).trim();
    let mapped = match trimmed {
        "귀검사" => "swordman",
        "여귀검사" => "atswordman",
        "격투가" => "fighter",
        "남격투가" => "atfighter",
        "거너" => "gunner",
        "여거너" => "atgunner",
        "마법사" => "mage",
        "남마법사" => "atmage",
        "프리스트" => "priest",
        "여프리스트" => "atpriest",
        "도적" => "thief",
        "나이트" => "knight",
        "마창사" => "demonic lancer",
        "총검사" => "agent",
        "아처" | "궁수" => "archer",
        "다크나이트" => "demonicswordman",
        "크리에이터" => "creatormage",
        other => other,
    };
    let norm = mapped.to_ascii_lowercase().replace(' ', "");
    (!norm.is_empty() && norm.bytes().all(|b| b.is_ascii_lowercase())).then_some(norm)
}

fn job(path: &str, script: &Script) -> Option<String> {
    if let Some(j) = script
        .string("animation job")
        .and_then(normalize_animation_job)
    {
        return Some(j);
    }
    let rest = path.strip_prefix("equipment/character/")?;
    let mut segs = rest.split('/');
    let first = segs.next()?;
    let second = segs.next().unwrap_or("");
    let inferred = if second.eq_ignore_ascii_case("at_avatar") {
        match first.to_ascii_lowercase().as_str() {
            "gunner" => "atgunner",
            "fighter" => "atfighter",
            "mage" => "atmage",
            "swordman" => "atswordman",
            "priest" => "atpriest",
            _ => first,
        }
    } else {
        first
    };
    let job = inferred.to_ascii_lowercase().replace(' ', "");
    (!job.is_empty() && job.bytes().all(|b| b.is_ascii_lowercase())).then_some(job)
}

fn avatar_tree_root(path: &str) -> Option<String> {
    let lower = path.to_ascii_lowercase();
    let rest = lower.strip_prefix("equipment/character/")?;
    let mut segs = rest.split('/');
    let dir = segs.next()?;
    let tree = segs.next()?;
    if tree == "avatar" || tree == "at_avatar" {
        Some(format!("equipment/character/{dir}/{tree}"))
    } else {
        None
    }
}

fn avatar_slot(script: &Script, path: &str) -> Option<&'static str> {
    if let Some(eq) = script.string("equipment type") {
        let cleaned = eq.trim().trim_matches(['[', ']', '`']).to_ascii_lowercase();
        let mapped = match cleaned.as_str() {
            "hat avatar" | "모자 아바타" => Some("cap"),
            "hair avatar" | "머리 아바타" => Some("hair"),
            "face avatar" | "얼굴 아바타" => Some("face"),
            "coat avatar" | "상의 아바타" => Some("coat"),
            "pants avatar" | "하의 아바타" => Some("pants"),
            "shoes avatar" | "신발 아바타" => Some("shoes"),
            "breast avatar" | "목가슴 아바타" => Some("neck"),
            "waist avatar" | "허리 아바타" => Some("belt"),
            "skin avatar" | "피부 아바타" => Some("skin"),
            "aurora avatar" | "오라 아바타" => Some("aura"),
            "weapon avatar" | "무기 아바타" => Some("weapon"),
            _ => None,
        };
        if mapped.is_some() {
            return mapped;
        }
    }
    let lower = path.to_ascii_lowercase();
    for seg in lower.split('/') {
        match seg {
            "cap" | "hat" => return Some("cap"),
            "hair" => return Some("hair"),
            "face" => return Some("face"),
            "coat" => return Some("coat"),
            "pants" => return Some("pants"),
            "shoes" => return Some("shoes"),
            "neck" | "breast" => return Some("neck"),
            "belt" | "waist" => return Some("belt"),
            "skin" => return Some("skin"),
            "aura" | "aurora" => return Some("aura"),
            _ => {}
        }
    }
    None
}

fn hide_tag_to_slot(raw: &str) -> Option<&'static str> {
    match raw
        .trim()
        .trim_matches(['[', ']', '`'])
        .to_ascii_lowercase()
        .as_str()
    {
        "hat avatar" | "cap" | "hat" | "모자 아바타" => Some("cap"),
        "hair avatar" | "hair" | "머리 아바타" => Some("hair"),
        "face avatar" | "face" | "얼굴 아바타" => Some("face"),
        "coat avatar" | "coat" | "상의 아바타" => Some("coat"),
        "pants avatar" | "pants" | "하의 아바타" => Some("pants"),
        "shoes avatar" | "shoes" | "신발 아바타" => Some("shoes"),
        "breast avatar" | "neck" | "breast" | "목가슴 아바타" => Some("neck"),
        "waist avatar" | "belt" | "waist" | "허리 아바타" => Some("belt"),
        "skin avatar" | "skin" | "피부 아바타" => Some("skin"),
        _ => None,
    }
}

fn find_default_avatar(
    source: &Source,
    tree_root: &str,
    slot: &str,
    require_zero_variation: bool,
    all_paths: &mut Option<Vec<String>>,
) -> Option<(String, Script)> {
    let candidates: &[&str] = match slot {
        "hair" => &["hair/ahair_default.equ"],
        "coat" => &["coat/acoat_default.equ"],
        "pants" => &["pants/apants_default.equ", "pants/apant_default.equ"],
        "shoes" => &["shoes/ashoes_default.equ"],
        "skin" => &["skin/askin_default.equ"],
        "cap" => &["cap/acap_default.equ"],
        "belt" => &["belt/abelt_default.equ"],
        "neck" => &["neck/aneck_default.equ"],
        "face" => &["face/aface_default.equ"],
        _ => &[],
    };
    for rel in candidates {
        let full = format!("{tree_root}/{rel}");
        if source.entry_size(&full).is_some()
            && let Some(script) = read_small(source, &full)
            && (!require_zero_variation || has_zero_variation(&script))
        {
            return Some((full, script));
        }
    }
    // Newer classes (e.g. Knight in S4A3) use numeric IDs like `113530000.equ` with `[variation] 0 0`.
    if !matches!(slot, "hair" | "coat" | "pants" | "shoes") {
        return None;
    }
    let dir_prefix = format!("{tree_root}/{slot}/");
    let paths = all_paths.get_or_insert_with(|| source.paths());
    let mut matches: Vec<&String> = paths
        .iter()
        .filter(|p| p.starts_with(&dir_prefix) && p.ends_with(".equ"))
        .collect();
    matches.sort_by_key(|p| {
        let fname = p.rsplit('/').next().unwrap_or(p);
        let priority = if fname.contains("default") {
            0
        } else if fname.ends_with("0000.equ") {
            1
        } else {
            2
        };
        (priority, p.as_str())
    });
    for cand in matches.into_iter().take(16) {
        if let Some(script) = read_small(source, cand)
            && has_zero_variation(&script)
            && script
                .field("grade")
                .first()
                .and_then(|a| a.int())
                .is_none_or(|g| g <= 1)
        {
            return Some((cand.clone(), script));
        }
    }
    None
}

fn has_zero_variation(script: &Script) -> bool {
    matches!(
        script.field("variation"),
        [a, b, ..] if a.int() == Some(0) && b.int() == Some(0)
    )
}

struct BodyBase {
    template: String,
    frame: usize,
    root_prefix: Option<(String, String)>,
}

fn resolve_body_base(source: &Source, class: &str) -> Option<BodyBase> {
    // 1) Modern PVF: `equipment/character/{class}.lay` -> `[waiting motion]`
    let lay = format!("equipment/character/{class}.lay");
    if let Some(motion) = read_small(source, &lay)
        && let Some(raw_ani) = motion.string("waiting motion")
        && let Some(ani) = resolve_ref(&lay, raw_ani, |p| source.entry_size(p).is_some())
        && let Some(base) = first_frame(source, &ani)
    {
        let template = base.path.to_ascii_lowercase().replace('\\', "/");
        let root_prefix = template
            .strip_suffix("_body%04d.img")
            .and_then(|s| s.rsplit_once("/skin/"))
            .map(|(r, p)| (r.to_owned(), p.to_owned()));
        return Some(BodyBase {
            template,
            frame: base.frame,
            root_prefix,
        });
    }

    // 2) `.chr` fallback across all eras (2006–2008 / S2 / S4 / V23)
    let mut chr_candidates: Vec<String> = vec![
        format!("character/{class}/{class}.chr"),
        format!("character/gunner/{class}.chr"),
        format!("character/fighter/{class}.chr"),
        format!("character/mage/{class}.chr"),
        format!("character/swordman/{class}.chr"),
        format!("character/priest/{class}.chr"),
    ];
    match class {
        "demonicswordman" => chr_candidates.push("character/swordman/dsswordman.chr".into()),
        "dsswordman" => chr_candidates.push("character/swordman/demonicswordman.chr".into()),
        "creator" => chr_candidates.push("character/mage/creatormage.chr".into()),
        "creatormage" => chr_candidates.push("character/mage/creator.chr".into()),
        "lancer" => chr_candidates.push("character/demoniclancer/demoniclancer.chr".into()),
        "demoniclancer" => chr_candidates.push("character/lancer/lancer.chr".into()),
        "agent" => chr_candidates.push("character/gunblader/gunblader.chr".into()),
        "gunblader" => chr_candidates.push("character/agent/agent.chr".into()),
        _ => {}
    }
    let try_chr = |chr_path: &str| -> Option<BodyBase> {
        let chr = read_small(source, chr_path)?;
        let raw_ani = chr.string("waiting motion")?;
        let ani = resolve_ref(chr_path, raw_ani, |p| source.entry_size(p).is_some())?;
        let base = first_frame(source, &ani)?;
        let mut template = base.path.to_ascii_lowercase().replace('\\', "/");
        if !template.contains("%04d")
            && let Some(body_img) = chr.string("body image path")
        {
            let norm = body_img.to_ascii_lowercase().replace('\\', "/");
            if norm.contains("%04d") {
                template = norm;
            }
        }
        let root_prefix = template
            .strip_suffix("_body%04d.img")
            .and_then(|s| s.rsplit_once("/skin/"))
            .map(|(r, p)| (r.to_owned(), p.to_owned()));
        Some(BodyBase {
            template,
            frame: base.frame,
            root_prefix,
        })
    };
    for chr_path in &chr_candidates {
        if let Some(found) = try_chr(chr_path) {
            return Some(found);
        }
    }
    // 3) Scan `character/character.lst` / `list/character.lst` if the class uses a non-standard `.chr` path
    for lst_path in ["character/character.lst", "list/character.lst"] {
        let Some(lst) = read_small(source, lst_path) else {
            continue;
        };
        for atom in &lst.atoms {
            let Some(raw) = atom.text() else {
                continue;
            };
            if !raw.to_ascii_lowercase().ends_with(".chr") {
                continue;
            }
            let norm = crate::core::catalog::normalize_rel_path(raw);
            let full = if source.entry_size(&norm).is_some() {
                norm
            } else {
                format!("character/{norm}")
            };
            if let Some(chr) = read_small(source, &full)
                && let Some(chr_job) = chr.string("job")
            {
                let norm_job = chr_job
                    .trim()
                    .trim_matches(['[', ']', '`'])
                    .to_ascii_lowercase()
                    .replace([' ', '_', '-'], "");
                if norm_job == class
                    && let Some(found) = try_chr(&full)
                {
                    return Some(found);
                }
            }
        }
    }
    None
}

fn expand_img_template(raw: &str, style: i32, color: i32) -> String {
    let lower = raw.to_ascii_lowercase().replace('\\', "/");
    let variant_2_2 = format!("{style:02}{color:02}");
    let variant_4 = format!("{:04}", style * 100 + color);
    if lower.contains("%02d%02d") {
        lower.replace("%02d%02d", &variant_2_2)
    } else if lower.contains("%04d") {
        lower.replace("%04d", &variant_4)
    } else {
        lower
    }
}

/// Find the slice of sections belonging to `class` (when a shared avatar has multiple `[animation job]` blocks).
fn variation_block_index(script: &Script, class: &str) -> Option<usize> {
    let mut current_job: Option<String> = None;
    let mut first_var: Option<usize> = None;
    for (idx, sec) in script.sections.iter().enumerate() {
        if sec.name == "animation job" {
            if let Some(raw) = script.data(sec).first().and_then(|a| a.text()) {
                current_job = normalize_animation_job(raw);
            }
        } else if sec.name == "variation" {
            if first_var.is_none() {
                first_var = Some(idx);
            }
            if current_job.as_deref() == Some(class) {
                return Some(idx);
            }
        }
    }
    first_var
}

fn collect_part_layers(
    source: &Source,
    (path, script): (&str, &Script),
    class: &str,
    base: &BodyBase,
    body: &mut String,
    owner: usize,
    layers: &mut Vec<(usize, i32, Icon)>,
) -> bool {
    let Some(var_idx) = variation_block_index(script, class) else {
        return false;
    };
    let [style, color, ..] = script.data(&script.sections[var_idx]) else {
        return false;
    };
    let (Some(style), Some(color)) = (style.int(), color.int()) else {
        return false;
    };
    if !(0..=9999).contains(&style) || !(0..=9999).contains(&color) {
        return false;
    }
    let variant_part = format!("{style:02}{color:02}");
    let variant_body = format!("{:04}", style.saturating_mul(100).saturating_add(color));
    if script.string("equipment type").is_some_and(|t| {
        let cleaned = t.trim().trim_matches(['[', ']', '`']).to_ascii_lowercase();
        cleaned == "skin avatar" || cleaned == "피부 아바타"
    }) {
        *body = variant_body;
        return true;
    }

    let before = layers.len();
    let block = script.sections[var_idx + 1..]
        .iter()
        .take_while(|s| !matches!(s.name.as_str(), "animation job" | "variation"));

    // Path A: modern `[layer variation]` + `.lay` sprite root/prefix
    if let Some((root, prefix)) = &base.root_prefix {
        let mut saw_layer_var = false;
        for section in block.clone().filter(|s| s.name == "layer variation") {
            saw_layer_var = true;
            let [z, key, ..] = script.data(section) else {
                return false;
            };
            let Some(z) = z.int() else {
                return false;
            };
            let Some(key) = key.text() else {
                return false;
            };
            let key = key.to_ascii_lowercase();
            let Some((piece, suffix)) = key.split_once('_') else {
                return false;
            };
            if piece.is_empty()
                || !piece.bytes().all(|b| b.is_ascii_lowercase())
                || !(1..=4).contains(&suffix.len())
                || !suffix.as_bytes()[0].is_ascii_lowercase()
                || !suffix
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
                || layers.len() >= 64
            {
                return false;
            }
            let icon = Icon {
                path: format!("{root}/{piece}/{prefix}_{piece}{variant_part}{suffix}.img"),
                frame: base.frame,
            };
            if !layers[before..]
                .iter()
                .any(|&(_, lz, ref li)| lz == z && li == &icon)
            {
                layers.push((owner, z, icon));
            }
        }
        if saw_layer_var {
            return layers.len() > before;
        }
    }

    // Path B: early PVF (2006–2008) `[layer]` + `[waiting motion]` directly in `.equ`
    let mut pending_z: Option<i32> = None;
    for section in block {
        match section.name.as_str() {
            "layer" => {
                pending_z = script.data(section).first().and_then(|a| a.int());
            }
            "waiting motion" => {
                if let (Some(z), Some(raw_ani)) = (
                    pending_z.take(),
                    script.data(section).first().and_then(|a| a.text()),
                ) && let Some(ani_path) =
                    resolve_ref(path, raw_ani, |p| source.entry_size(p).is_some())
                    && let Some(frame) = first_frame(source, &ani_path)
                {
                    let img_path = expand_img_template(&frame.path, style, color);
                    let icon = Icon {
                        path: img_path,
                        frame: frame.frame,
                    };
                    if layers.len() < 64
                        && !layers[before..]
                            .iter()
                            .any(|&(_, lz, ref li)| lz == z && li == &icon)
                    {
                        layers.push((owner, z, icon));
                    }
                }
            }
            _ => {}
        }
    }
    layers.len() > before
}

impl Outfit {
    pub(super) fn read(source: &Source, parts: &[(&str, Script)]) -> Option<Self> {
        let (first_path, first_script) = parts.first()?;
        let class = job(first_path, first_script)?;
        let base = resolve_body_base(source, &class)?;

        // Collect slots already provided by the caller and all `[hide equipment]` / `[hide layer]` rules.
        let mut covered_slots: HashSet<&'static str> = HashSet::new();
        let mut hidden_slots: HashSet<&'static str> = HashSet::new();
        // Store `(source_part_idx, hidden_z_order)` so a piece's `[hide layer]` never hides itself.
        let mut hidden_orders: Vec<(usize, i32)> = Vec::new();
        for (part_idx, (path, script)) in parts.iter().enumerate() {
            if job(path, script)? != class {
                return None;
            }
            let own_slot = avatar_slot(script, path);
            if let Some(s) = own_slot {
                covered_slots.insert(s);
            }
            for sec in script.all("hide equipment") {
                for atom in script.data(sec) {
                    if let Some(raw) = atom.text()
                        && let Some(h) = hide_tag_to_slot(raw)
                        && Some(h) != own_slot
                    {
                        hidden_slots.insert(h);
                    }
                }
            }
            for sec in script.all("hide layer") {
                for atom in script.data(sec) {
                    if let Some(order) = atom.int() {
                        hidden_orders.push((part_idx, order));
                    }
                }
            }
        }

        // Load default outfit pieces for uncovered slots so the character is properly clothed, not naked.
        let mut default_parts: Vec<(String, Script)> = Vec::new();
        if let Some(tree_root) = avatar_tree_root(first_path) {
            let mut all_paths = None;
            let default_slots: [(&str, bool); 9] = [
                ("hair", false),
                ("coat", false),
                ("pants", false),
                ("shoes", false),
                ("skin", false),
                ("cap", true),
                ("belt", true),
                ("neck", true),
                ("face", true),
            ];
            for (slot, require_zero) in default_slots {
                if covered_slots.contains(slot) || hidden_slots.contains(slot) {
                    continue;
                }
                if let Some((def_path, def_script)) =
                    find_default_avatar(source, &tree_root, slot, require_zero, &mut all_paths)
                {
                    default_parts.push((def_path, def_script));
                }
            }
        }

        let mut owned_layers: Vec<(usize, i32, Icon)> = Vec::new();
        let mut body = String::from("0000");

        // Render caller's pieces first (every requested piece must yield valid layers, or fail as before).
        for (part_idx, (path, script)) in parts.iter().enumerate() {
            let slot = avatar_slot(script, path);
            if slot.is_some_and(|s| hidden_slots.contains(s)) {
                continue;
            }
            if !collect_part_layers(
                source,
                (path, script),
                &class,
                &base,
                &mut body,
                part_idx,
                &mut owned_layers,
            ) {
                return None;
            }
        }

        // Add default outfit pieces best-effort (never fail the preview if a default piece lacks layers).
        let default_owner = usize::MAX;
        for (path, script) in &default_parts {
            let _ = collect_part_layers(
                source,
                (path, script),
                &class,
                &base,
                &mut body,
                default_owner,
                &mut owned_layers,
            );
        }

        // Remove any layers explicitly hidden via `[hide layer]` by another piece.
        if !hidden_orders.is_empty() {
            owned_layers.retain(|&(owner, z, _)| {
                !hidden_orders
                    .iter()
                    .any(|&(src, hidden_z)| hidden_z == z && src != owner)
            });
        }

        let mut layers: Vec<(i32, Icon)> = owned_layers
            .into_iter()
            .map(|(_, z, icon)| (z, icon))
            .collect();

        let body_path = if base.template.contains("%04d") {
            base.template.replace("%04d", &body)
        } else {
            base.template.clone()
        };
        layers.push((
            1000,
            Icon {
                path: body_path,
                frame: base.frame,
            },
        ));
        layers.sort_by_key(|(z, _)| *z);
        Some(Self { layers })
    }

    pub fn render(&self, packs: &ImagePackLibrary) -> Option<OutfitImage> {
        self.render_while(packs, &|| true)
    }

    pub(crate) fn render_while(
        &self,
        packs: &ImagePackLibrary,
        active: &(dyn Fn() -> bool + Sync),
    ) -> Option<OutfitImage> {
        let mut frames = Vec::new();
        let (mut left, mut top, mut right, mut bottom) = (i32::MAX, i32::MAX, i32::MIN, i32::MIN);
        let mut bytes = 0;
        let mut transparent = 0;
        for (_, layer) in &self.layers {
            if !active() {
                return None;
            }
            // A transparent idle frame is still a valid layer (e.g. a back shoe).
            let Ok(img) = packs.decode_img_frame_modulo(&layer.path, layer.frame, Some(active))
            else {
                continue;
            };
            if img.rgba.as_chunks::<4>().0.iter().all(|p| p[3] == 0) {
                transparent += 1;
                continue;
            }
            bytes += img.rgba.len();
            if bytes > 16 * 1024 * 1024 {
                return None;
            }
            left = left.min(img.key_x);
            top = top.min(img.key_y);
            right = right.max(img.key_x.checked_add(img.width as i32)?);
            bottom = bottom.max(img.key_y.checked_add(img.height as i32)?);
            frames.push(img);
        }
        let width = right.checked_sub(left)?;
        let height = bottom.checked_sub(top)?;
        if !(1..=1024).contains(&width) || !(1..=1024).contains(&height) {
            return None;
        }
        let mut rgba = vec![0; (width * height * 4) as usize];
        let mut dest = RgbaSurfaceMut {
            rgba: &mut rgba,
            width: width as usize,
            height: height as usize,
        };
        for img in &frames {
            blit_rgba(
                &mut dest,
                RgbaSurface {
                    width: img.width as usize,
                    height: img.height as usize,
                    rgba: &img.rgba,
                },
                (img.key_x - left, img.key_y - top),
            );
        }
        Some(OutfitImage {
            width: width as u32,
            height: height as u32,
            rgba,
            layers: frames.len() + transparent,
            expected: self.layers.len(),
        })
    }
}

// SPDX-License-Identifier: GPL-3.0-only
//! Relative, root-based, and `%s/` template PVF path resolution for Ctrl+Click / F12 jumps
//! and mouse-near `.ani` / `.img` media previews.

const PATH_EXTS: &[&str] = &[
    ".ani", ".act", ".img", ".ptl", ".atk", ".als", ".skl", ".obj", ".equ", ".stk", ".chr", ".mob",
    ".ai", ".aic", ".lst", ".str", ".nut", ".etc", ".dgn", ".map", ".twn", ".npc", ".qst", ".ui",
    ".xui", ".xml", ".txt", ".rgn", ".lay", ".shp", ".co", ".wdm", ".lua", ".cos", ".atlas",
    ".skel", ".json", ".evt", ".cre", ".pet", ".apn", ".apd", ".ora", ".cmt", ".emo", ".skn",
    ".msn", ".exj", ".con", ".cam", ".dat", ".tbl",
];

/// A reference the editor can follow in the archive or mounted image library.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ArchiveLink {
    File(String),
    Directory(String),
    ImageDirectory(String),
}

pub fn looks_like_path(s: &str) -> bool {
    let trimmed = s.trim();
    if trimmed.is_empty() || trimmed.contains(['\n', '\r']) {
        return false;
    }
    if trimmed.contains(['/', '\\']) {
        return true;
    }
    let Some((_, ext)) = trimmed.rsplit_once('.') else {
        return false;
    };
    PATH_EXTS
        .iter()
        .any(|known| ext.eq_ignore_ascii_case(&known[1..]))
        || (ext.len() == 3 && super::lst::is_lst_path(trimmed))
}

/// Resolves a referenced path string relative to `current_path_lower` first, then from archive root,
/// with automatic `%s/` character/job motion expansion (e.g. `equipment/character/mage.lay` ->
/// `character/mage/animation/...`).
pub fn resolve_ref(
    current_path_lower: &str,
    raw: &str,
    exists: impl Fn(&str) -> bool,
) -> Option<String> {
    resolve_ref_impl(current_path_lower, raw, exists, false, |_, _| None)
}

/// Same as `resolve_ref`, plus ancestor-directory module resolution and an optional archive
/// suffix lookup fallback for `%s/` templates or cross-directory `.ani` references.
pub fn resolve_ref_with_fallback(
    current_path_lower: &str,
    raw: &str,
    exists: impl Fn(&str) -> bool,
    find_by_suffix: impl Fn(&str, Option<&str>) -> Option<String>,
) -> Option<String> {
    resolve_ref_impl(current_path_lower, raw, exists, true, find_by_suffix)
}

fn resolve_ref_impl(
    current_path_lower: &str,
    raw: &str,
    exists: impl Fn(&str) -> bool,
    allow_ancestor_walk: bool,
    find_by_suffix: impl Fn(&str, Option<&str>) -> Option<String>,
) -> Option<String> {
    let cleaned = raw
        .trim()
        .trim_matches(|c| matches!(c, '`' | '\'' | '"'))
        .trim()
        .replace('\\', "/")
        .to_ascii_lowercase();
    if cleaned.is_empty() {
        return None;
    }

    let dir = current_path_lower
        .rsplit_once('/')
        .map(|(d, _)| d)
        .unwrap_or("");

    // 1. `%s/` template expansion (standard in `equipment/character/<job>.lay` and avatar `.equ`).
    if let Some(tail) = extract_percent_s_tail(&cleaned) {
        let job_hint = infer_job_hint(current_path_lower);
        if let Some(ref job) = job_hint {
            for cand in job_template_candidates(job, &tail, dir) {
                if exists(&cand) {
                    return Some(cand);
                }
            }
        }
        if !dir.is_empty() {
            for cand in [
                normalize_rel(&format!("{dir}/{tail}")),
                normalize_rel(&format!("{dir}/animation/{tail}")),
            ] {
                if !cand.is_empty() && exists(&cand) {
                    return Some(cand);
                }
            }
        }
        let suffix = format!("/{tail}");
        if let Some(hit) = find_by_suffix(&suffix, job_hint.as_deref()) {
            return Some(hit);
        }
        return None;
    }

    // 2. Direct relative resolution, then walk ancestor directories upward for
    //    module-root-relative references (e.g. `aradadventure/activeobject/character/normal/foo.evt`
    //    referencing `action/bar.evt` -> `aradadventure/action/bar.evt`).
    if !cleaned.starts_with('/') && !dir.is_empty() {
        let rel = normalize_rel(&format!("{dir}/{cleaned}"));
        if !rel.is_empty() && exists(&rel) {
            return Some(rel);
        }
        if allow_ancestor_walk {
            let mut ancestor = dir;
            while let Some((parent, _)) = ancestor.rsplit_once('/') {
                if parent.is_empty() {
                    break;
                }
                let cand = normalize_rel(&format!("{parent}/{cleaned}"));
                if !cand.is_empty() && exists(&cand) {
                    return Some(cand);
                }
                ancestor = parent;
            }
        }
    }

    // 3. Root-relative resolution.
    let root = normalize_rel(cleaned.trim_start_matches('/'));
    if !root.is_empty() && exists(&root) {
        return Some(root);
    }

    // Bare domain references can omit the archive's canonical top-level directory.
    if !cleaned.starts_with('/')
        && !cleaned
            .split('/')
            .any(|segment| matches!(segment, "." | ".."))
        && let Some((_, ext)) = root.rsplit_once('.')
    {
        let prefixes: &[&str] = match ext {
            "equ" => &["equipment"],
            "stk" => &["stackable"],
            "skl" => &["skill"],
            "mob" => &["monster"],
            "npc" => &["npc"],
            "obj" => &["passiveobject"],
            "qst" => &["n_quest", "quest"],
            "dgn" => &["dungeon"],
            "map" => &["map"],
            "twn" => &["town"],
            "rgn" => &["region"],
            "aic" => &["aicharacter"],
            "cre" => &["creature"],
            "apd" | "apn" => &["appendage"],
            "ora" => &["aura"],
            "shp" => &["itemshop", "cashshop"],
            "ptl" => &["particle"],
            "chr" => &["character"],
            "cmt" => &["cinematic"],
            "emo" => &["chatemoticon"],
            "skn" => &["skin"],
            "evt" => &["event", "action", "aradadventure/action"],
            _ => &[],
        };
        for prefix in prefixes {
            if !root.starts_with(&format!("{prefix}/")) {
                let candidate = format!("{prefix}/{root}");
                if exists(&candidate) {
                    return Some(candidate);
                }
            }
        }
    }

    // 4. Smart fallback for character/monster `.ani` references missing a directory prefix
    //    (e.g. `animation/stay.ani` or bare `stay.ani` referenced from a job/avatar file).
    if cleaned.ends_with(".ani") {
        let job_hint = infer_job_hint(current_path_lower);
        if let Some(ref job) = job_hint {
            for cand in job_template_candidates(job, cleaned.trim_start_matches('/'), dir) {
                if exists(&cand) {
                    return Some(cand);
                }
            }
        }
        let suffix = if cleaned.starts_with('/') {
            cleaned
        } else {
            format!("/{cleaned}")
        };
        if let Some(hit) = find_by_suffix(&suffix, job_hint.as_deref()) {
            return Some(hit);
        }
    }

    None
}

fn extract_percent_s_tail(cleaned: &str) -> Option<String> {
    let pos = cleaned.find("%s")?;
    let after = cleaned[pos + 2..].trim_start_matches('/');
    if after.is_empty() {
        return None;
    }
    Some(normalize_rel(after))
}

/// Extracts character/job identifier from paths like:
/// - `equipment/character/mage.lay` -> `Some("mage")`
/// - `equipment/character/atgunner.lay` -> `Some("atgunner")`
/// - `equipment/character/swordman/avatar/coat/...` -> `Some("swordman")`
/// - `character/gunner/atgunner.chr` -> `Some("atgunner")`
/// - `skill/gunner/g2.skl` -> `Some("gunner")`
fn infer_job_hint(current_path_lower: &str) -> Option<String> {
    let p = current_path_lower.replace('\\', "/").to_ascii_lowercase();
    let parts: Vec<&str> = p.split('/').filter(|s| !s.is_empty()).collect();

    // Direct `equipment/character/<job>.lay` or `character/<job>.chr` (stem is the job name).
    if parts.len() >= 2
        && parts[parts.len() - 2] == "character"
        && let Some(last) = parts.last()
        && let Some(stem) = last
            .strip_suffix(".lay")
            .or_else(|| last.strip_suffix(".chr"))
        && !stem.is_empty()
    {
        return Some(stem.to_owned());
    }

    // `character/<job>/...`, `equipment/character/<job>/...`, `skill/<job>/...`, `aicharacter/<job>/...`
    for (i, &seg) in parts.iter().enumerate() {
        if matches!(seg, "character" | "skill" | "aicharacter")
            && let Some(&next) = parts.get(i + 1)
            && !next.contains('.')
        {
            if let Some(last) = parts.last()
                && let Some(stem) = last.strip_suffix(".chr")
                && stem.starts_with("at")
                && stem.ends_with(next)
            {
                return Some(stem.to_owned());
            }
            return Some(next.to_owned());
        }
    }

    if let Some(last) = parts.last()
        && let Some(stem) = last
            .strip_suffix(".lay")
            .or_else(|| last.strip_suffix(".chr"))
        && !stem.is_empty()
    {
        return Some(stem.to_owned());
    }
    None
}

fn job_template_candidates(job: &str, tail: &str, cur_dir: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut push = |p: String| {
        if !p.is_empty() && !out.contains(&p) {
            out.push(p);
        }
    };

    // Female Gunner / Male Fighter / Male Mage special animation folder conventions in DNF PVF:
    // e.g. `atgunner.lay` -> `character/gunner/atanimation/<motion>.ani` (AvatarStudioCatalog.cs)
    match job {
        "atgunner" => {
            push(normalize_rel(&format!(
                "character/gunner/atanimation/{tail}"
            )));
            push(normalize_rel(&format!(
                "character/atgunner/animation/{tail}"
            )));
            push(normalize_rel(&format!("character/gunner/{tail}")));
        }
        "atfighter" => {
            push(normalize_rel(&format!(
                "character/fighter/atanimation/{tail}"
            )));
            push(normalize_rel(&format!(
                "character/atfighter/animation/{tail}"
            )));
            push(normalize_rel(&format!("character/fighter/{tail}")));
        }
        "atmage" => {
            push(normalize_rel(&format!("character/mage/atanimation/{tail}")));
            push(normalize_rel(&format!("character/atmage/animation/{tail}")));
            push(normalize_rel(&format!("character/mage/{tail}")));
        }
        "atswordman" => {
            push(normalize_rel(&format!(
                "character/swordman/atanimation/{tail}"
            )));
            push(normalize_rel(&format!(
                "character/atswordman/animation/{tail}"
            )));
            push(normalize_rel(&format!("character/swordman/{tail}")));
        }
        "atpriest" => {
            push(normalize_rel(&format!(
                "character/priest/atanimation/{tail}"
            )));
            push(normalize_rel(&format!(
                "character/atpriest/animation/{tail}"
            )));
            push(normalize_rel(&format!("character/priest/{tail}")));
        }
        "dsswordman" | "demonicswordman" => {
            push(normalize_rel(&format!(
                "character/swordman/animation/{tail}"
            )));
            push(normalize_rel(&format!(
                "character/demonicswordman/animation/{tail}"
            )));
            push(normalize_rel(&format!("character/swordman/{tail}")));
        }
        "creatormage" | "creator" => {
            push(normalize_rel(&format!("character/mage/animation/{tail}")));
            push(normalize_rel(&format!(
                "character/creatormage/animation/{tail}"
            )));
            push(normalize_rel(&format!("character/mage/{tail}")));
        }
        "lancer" | "demoniclancer" => {
            push(normalize_rel(&format!(
                "character/demoniclancer/animation/{tail}"
            )));
            push(normalize_rel(&format!("character/demoniclancer/{tail}")));
            push(normalize_rel(&format!("character/lancer/animation/{tail}")));
            push(normalize_rel(&format!("character/lancer/{tail}")));
        }
        "agent" | "gunblader" => {
            push(normalize_rel(&format!(
                "character/gunblader/animation/{tail}"
            )));
            push(normalize_rel(&format!("character/gunblader/{tail}")));
            push(normalize_rel(&format!("character/agent/animation/{tail}")));
            push(normalize_rel(&format!("character/agent/{tail}")));
        }
        _ => {}
    }

    push(normalize_rel(&format!("character/{job}/animation/{tail}")));
    push(normalize_rel(&format!("character/{job}/{tail}")));
    push(normalize_rel(&format!(
        "equipment/character/{job}/animation/{tail}"
    )));
    if !cur_dir.is_empty() {
        push(normalize_rel(&format!("{cur_dir}/{job}/{tail}")));
    }
    out
}

fn normalize_rel(path: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for seg in path.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            s => parts.push(s),
        }
    }
    parts.join("/")
}

// ---------------------------------------------------------------------------
// PVF media reference & adjacent frame-index heuristics (for editor hover)
// ---------------------------------------------------------------------------

pub fn is_media_ref_path(raw: &str) -> bool {
    let trimmed = raw.trim();
    let bytes = trimmed.as_bytes();
    bytes.len() > 4
        && (bytes[bytes.len() - 4..].eq_ignore_ascii_case(b".img")
            || bytes[bytes.len() - 4..].eq_ignore_ascii_case(b".ani"))
}

/// Looks for a non-negative frame integer immediately after `after_col` on `line`,
/// or as the sole leading integer on the next non-empty line (Classic structured `[icon]` layout).
pub fn extract_adjacent_frame_index(
    lines: &[String],
    line: usize,
    after_col: usize,
) -> Option<usize> {
    let s = lines.get(line).map(String::as_str).unwrap_or("");
    if let Some(rest) = s.get(after_col..) {
        let tail = rest.trim_start();
        if !tail.is_empty() && !tail.starts_with("//") {
            let first_word = tail.split_whitespace().next()?;
            return first_word.parse::<usize>().ok();
        }
    }
    let mut next = line + 1;
    while next < lines.len() && next <= line + 2 {
        let nl = lines[next].trim();
        if nl.is_empty() || nl.starts_with("//") {
            next += 1;
            continue;
        }
        if nl.starts_with('[') || nl.starts_with('`') || nl.starts_with('\'') {
            return None;
        }
        let first = nl.split_whitespace().next()?;
        return first.parse::<usize>().ok();
    }
    None
}

/// Checks whether a frame number token at `num_start` on `line` is immediately preceded by an `.img` path.
pub fn preceding_img_on_line_or_prev(
    lines: &[String],
    line: usize,
    num_start: usize,
) -> Option<(String, std::ops::Range<usize>)> {
    let s = lines.get(line)?;
    let before = s.get(..num_start)?.trim_end();
    if let Some(img) = trailing_quoted_img(before) {
        return Some(img);
    }
    if before.is_empty() && line > 0 {
        let prev = lines[line - 1].trim();
        if let Some((path, range)) = trailing_quoted_img(prev)
            && range.start == 0
        {
            return Some((path, num_start..num_start));
        }
    }
    None
}

fn trailing_quoted_img(text: &str) -> Option<(String, std::ops::Range<usize>)> {
    let q = text.chars().next_back()?;
    if !matches!(q, '`' | '\'' | '"') {
        return None;
    }
    let end = text.len() - 1;
    let open = text[..end].rfind(q)?;
    let inner = text[open + 1..end].trim();
    inner
        .to_ascii_lowercase()
        .ends_with(".img")
        .then(|| (inner.to_owned(), open..text.len()))
}

/// Finds a single/double-quoted `.img` or `.ani` path covering `col` on a plain-text line.
pub fn quoted_media_at_col(line: &str, col: usize) -> Option<(String, std::ops::Range<usize>)> {
    for quote in ['\'', '"'] {
        let mut idx = 0usize;
        while let Some(rel) = line[idx..].find(quote) {
            let start = idx + rel;
            let after = start + 1;
            let Some(end_rel) = line[after..].find(quote) else {
                break;
            };
            let end = after + end_rel + 1;
            if (start..end).contains(&col) {
                let inner = line[after..after + end_rel].trim();
                if is_media_ref_path(inner) {
                    return Some((inner.to_owned(), start..end));
                }
            }
            idx = end;
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_module_ancestor_relative_evt_paths() {
        let cur = "aradadventure/activeobject/character/normal/archer_muse.evt";
        let files = [
            "aradadventure/action/archer_muse.evt",
            "aradadventure/action/archer_muse_30.evt",
        ];
        let exists = |p: &str| files.contains(&p);
        assert_eq!(
            resolve_ref_with_fallback(cur, "`action/Archer_Muse.evt`", exists, |_, _| None)
                .as_deref(),
            Some("aradadventure/action/archer_muse.evt")
        );
        assert_eq!(
            resolve_ref_with_fallback(cur, "`action/Archer_Muse_30.evt`", exists, |_, _| None)
                .as_deref(),
            Some("aradadventure/action/archer_muse_30.evt")
        );
    }

    #[test]
    fn immediate_relative_beats_ancestor_and_leading_slash_stays_root_anchored() {
        let cur = "aradadventure/activeobject/character/normal/archer_muse.evt";
        let files = [
            "aradadventure/activeobject/character/normal/action/archer_muse.evt",
            "aradadventure/action/archer_muse.evt",
            "action/archer_muse.evt",
        ];
        let exists = |p: &str| files.contains(&p);
        assert_eq!(
            resolve_ref_with_fallback(cur, "action/Archer_Muse.evt", exists, |_, _| None)
                .as_deref(),
            Some("aradadventure/activeobject/character/normal/action/archer_muse.evt")
        );
        assert_eq!(
            resolve_ref_with_fallback(cur, "/action/Archer_Muse.evt", exists, |_, _| None)
                .as_deref(),
            Some("action/archer_muse.evt")
        );
    }
}

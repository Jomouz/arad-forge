// SPDX-License-Identifier: GPL-3.0-only
//! Stable before/after probe: uses the same public hover API on every source snapshot.
use arad_forge::core::catalog::TagStore;
use arad_forge::core::script::{structure::analyze, syntax::line_string_states};
use arad_forge::service::WorkspaceSession;

fn main() {
    let mut session = WorkspaceSession::new_ephemeral();
    session.tag_store = TagStore::from_tsv(include_str!("../assets/tag_comments.tsv"));
    session.annotations.right.prefer_native_comments = false;
    for (path, text) in [
        (
            "equipment/character/common/amulet/n_brch_ftopaz.equ",
            "[equipment type] `[amulet]` 16",
        ),
        ("equipment/title.equ", "[equipment type] `[title name]` 16"),
        ("equipment/wrist.equ", "[equipment type]\n`[wrist]` 16"),
        ("equipment/ring.equ", "[equipment type] `[ring]` 16"),
        (
            "equipment/unknown.equ",
            "[equipment type] `[future type]` 16",
        ),
        ("equipment/sample.equ", "[attach type] `[sealing]`"),
        ("quest/sample.qst", "[grade] `[daily]`"),
        ("equipment/sample.equ", "[rarity] 2"),
        ("equipment/amulet.equ", "[sub type] 0"),
    ] {
        session.selected_path = Some(path.into());
        let lines: Vec<String> = text.lines().map(str::to_owned).collect();
        let doc = analyze(&lines, &line_string_states(&lines));
        let sec = &doc.sections[0];
        let hover = session.describe_tag_hover(
            &format!("[{}]", sec.name),
            &sec.norm,
            sec.line,
            &sec.col,
            &doc.sections,
            &lines,
        );
        println!(
            "{path} | {} | summary={} | hover={}",
            text.replace('\n', " / "),
            session
                .resolve_tag_summary(&sec.norm, 80)
                .unwrap_or_default(),
            hover
                .lines
                .first()
                .map(|(s, _)| s.lines().next().unwrap_or(""))
                .unwrap_or("")
        );
    }
}

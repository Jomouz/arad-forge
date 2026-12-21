// SPDX-License-Identifier: GPL-3.0-only
//! Workbench view panels composing reusable widgets and dispatching actions to `AradForgeApp`.

pub(crate) mod about;
pub(crate) mod ai_assist;
pub(crate) mod annotation_import;
pub(crate) mod annotations;
#[cfg(any(windows, target_os = "macos"))]
pub(crate) mod archive_drag;
pub(crate) mod archive_drop;
pub(crate) mod audio;
pub(crate) mod batch;
pub(crate) mod compare;
pub(crate) mod diagnostics;
pub(crate) mod dialogs;
pub(crate) mod explorer;
pub(crate) mod game_data;
pub(crate) mod inspector;
pub(crate) mod lst_check;
pub(crate) mod media;
pub(crate) mod palette;
pub(crate) mod row_icons;
pub(crate) mod sound;
mod thumbnail;
pub(crate) mod toolbar;
pub(crate) mod tree_ops;
pub(crate) mod welcome;
pub(crate) mod workspace;

const SELECTED_ROW_ACCENT_MIX: f32 = 0.20;

/// Within a stable row key, remember the menu owner even after the pointer
/// moves into the popup. A context click must not navigate the document.
fn menu_target(ui: &mut cpui::Ui<'_>, style: cpui::Style, selected: bool) -> cpui::Style {
    let t = ui.theme();
    if ui.local("row-menu-open", || false) {
        style.bg(t.surface.mix(t.accent, 0.16)).border(1, t.accent)
    } else if selected {
        style.bg(t.surface.mix(t.accent, SELECTED_ROW_ACCENT_MIX))
    } else {
        style
    }
}

fn track_menu<R>(ui: &mut cpui::Ui<'_>, result: Option<R>) -> Option<R> {
    let open = result.is_some();
    if ui.local_mut(
        "row-menu-open",
        || false,
        |last| std::mem::replace(last, open),
    ) != open
    {
        ui.request_repaint();
    }
    result
}

/// Keep the file name and its immediate parent readable before more distant ancestors.
/// Separate runs let the layout engine fit the path using the actual font and DPI.
fn path_label(ui: &mut cpui::Ui<'_>, path: &str, tip: &str, focused: bool) {
    let (directory, file) = match path.rfind(['/', '\\']) {
        Some(i) => path.split_at(i + 1),
        None => ("根目录 / ", path),
    };
    let split = directory
        .trim_end_matches(['/', '\\'])
        .rfind(['/', '\\'])
        .map_or(0, |i| i + 1);
    let (ancestors, parent) = directory.split_at(split);
    if !ancestors.is_empty() {
        ui.text(ancestors).muted().truncate().tooltip(tip);
    }
    ui.text(parent)
        .muted()
        .truncate()
        .layout_priority(1.0)
        .tooltip(tip);
    let name = ui.text(file).font_medium().truncate().layout_priority(2.0);
    let name = if focused { name } else { name.muted() };
    name.tooltip(tip);
}

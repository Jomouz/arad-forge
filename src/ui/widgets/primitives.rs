// SPDX-License-Identifier: GPL-3.0-only
//! Shared CPUI micro-components and helpers used across `toolbar`, `explorer`,
//! `inspector`, `annotations`, `dialogs`, and `welcome`.

use cpui::{IconName, Style, Theme, Ui};

use crate::core::catalog::KNOWN_FILE_TYPE_EXTS;

/// Standard bordered surface card container style.
pub fn card_style(t: &Theme, highlighted: bool) -> Style {
    Style::column()
        .w_fill()
        .p(10)
        .gap(6)
        .rounded(t.radius_sm)
        .border(
            1,
            if highlighted {
                t.accent.alpha(0.55)
            } else {
                t.border
            },
        )
        .bg(if highlighted {
            t.background.mix(t.accent, 0.10)
        } else {
            t.background
        })
}

/// Compact ghost icon-only toolbar button.
pub fn icon_btn(ui: &mut Ui<'_>, label: &str, icon: IconName, tip: &str) -> bool {
    ui.button(label)
        .icon(icon)
        .icon_only()
        .ghost()
        .small()
        .tooltip(tip)
        .clicked()
}

/// Compact toggleable icon-only button (`outline` when active, `ghost` when inactive).
pub fn toggle_icon_btn(
    ui: &mut Ui<'_>,
    label: &str,
    icon: IconName,
    active: bool,
    tip: &str,
) -> bool {
    let b = ui.button(label).icon(icon).icon_only().small().tooltip(tip);
    let b = if active { b.outline() } else { b.ghost() };
    b.clicked()
}

/// Centered empty-state placeholder with optional icon, title, and muted hint.
pub fn empty_state(ui: &mut Ui<'_>, icon: Option<IconName>, title: &str, hint: Option<&str>) {
    ui.column()
        .fill()
        .justify_center()
        .items_center()
        .gap(8)
        .px(12)
        .children(|ui| {
            if let Some(ic) = icon {
                ui.icon(ic).size(24);
            }
            ui.text(title).font_medium();
            if let Some(h) = hint {
                ui.text(h).text_sm().muted();
            }
        });
}

/// Dropdown menu boolean toggle item; flips `*value` on click and returns `true` when toggled.
pub fn menu_toggle(ui: &mut Ui<'_>, label: &str, icon: IconName, value: &mut bool) -> bool {
    if ui.menu_item(label).icon(icon).checked(*value).clicked() {
        *value = !*value;
        true
    } else {
        false
    }
}

/// Compact bookmark card with monospace tag, optional source badge, edit button, and one-line summary.
/// Returns `true` when the edit button is clicked.
pub fn render_bookmark_card(
    ui: &mut Ui<'_>,
    tag_label: &str,
    badge_txt: Option<&str>,
    is_custom: bool,
    comment: &str,
    edit_tip: &str,
    t: &Theme,
) -> bool {
    let mut edit_clicked = false;
    ui.column().fill().pb(4).children(|ui| {
        let card = Style::column()
            .fill()
            .px(7)
            .py(4)
            .gap(2)
            .rounded(t.radius_sm)
            .border(
                1,
                if is_custom {
                    t.accent.alpha(0.45)
                } else {
                    t.border
                },
            )
            .bg(t.background);
        ui.container(card).children(|ui| {
            ui.row().w_fill().items_center().gap(4).children(|ui| {
                ui.row()
                    .fill()
                    .items_center()
                    .gap(6)
                    .overflow_hidden()
                    .children(|ui| {
                        ui.text(tag_label)
                            .text_sm()
                            .mono()
                            .font_semibold()
                            .truncate()
                            .tooltip(tag_label);
                        if let Some(badge) = badge_txt {
                            if is_custom {
                                ui.badge(badge).primary();
                            } else {
                                ui.text(badge).text_sm().muted();
                            }
                        }
                    });
                if icon_btn(ui, "编辑书签", IconName::Edit, edit_tip) {
                    edit_clicked = true;
                }
            });
            let summary = crate::core::catalog::clean_bookmark_summary(comment, 34);
            ui.text(summary.as_deref().unwrap_or(comment))
                .text_sm()
                .muted()
                .truncate()
                .w_fill()
                .tooltip(comment);
        });
    });
    edit_clicked
}

pub(crate) fn bookmark_file_type_select(
    ui: &mut Ui<'_>,
    extension: &mut Option<String>,
    width: f32,
) {
    let mut options: Vec<_> = KNOWN_FILE_TYPE_EXTS
        .iter()
        .map(|&(ext, label)| ((!ext.is_empty()).then_some(ext), label))
        .collect();
    let mut selected = extension.as_deref();
    let custom_label;
    if let Some(ext) = selected
        && !options.iter().any(|(value, _)| *value == selected)
    {
        custom_label = format!(".{ext}");
        options.push((selected, custom_label.as_str()));
    }
    ui.select(&mut selected, &options)
        .w(width)
        .aria_label("文件类型");
    if selected != extension.as_deref() {
        *extension = selected.map(str::to_owned);
    }
}

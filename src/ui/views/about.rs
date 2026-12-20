// SPDX-License-Identifier: GPL-3.0-only
//! Application details and credits.

use std::sync::OnceLock;

use cpui::{Bitmap, IconName, Style, Ui};

use crate::ui::shell::AradForgeApp;

struct AboutAuthor {
    name: &'static str,
    email: Option<&'static str>,
    avatar: Option<Bitmap>,
}

impl AboutAuthor {
    fn from_assets(profile: &'static [u8], avatar: &[u8]) -> Option<Self> {
        let text = std::str::from_utf8(profile).ok()?;
        let mut lines = text.trim_start_matches('\u{feff}').lines().map(str::trim);
        let name = lines.next().filter(|name| !name.is_empty())?;
        let email = lines.next().filter(|email| !email.is_empty());
        Some(Self {
            name,
            email,
            avatar: Bitmap::from_png(avatar).ok(),
        })
    }

    fn embedded() -> Option<&'static Self> {
        static AUTHOR: OnceLock<Option<AboutAuthor>> = OnceLock::new();
        AUTHOR
            .get_or_init(|| {
                Self::from_assets(
                    include_bytes!(concat!(env!("OUT_DIR"), "/about-author.txt")),
                    include_bytes!(concat!(env!("OUT_DIR"), "/about-avatar.png")),
                )
            })
            .as_ref()
    }

    fn render(&self, ui: &mut Ui<'_>) {
        let theme = ui.theme();
        ui.container(
            Style::row()
                .w_fill()
                .items_center()
                .gap(14)
                .p(14)
                .rounded(theme.radius)
                .border(1, theme.border)
                .bg(theme.background),
        )
        .children(|ui| {
            let avatar = ui.avatar(self.name).size(56);
            drop(match &self.avatar {
                Some(bitmap) => avatar.image(bitmap),
                None => avatar,
            });

            ui.column().w_fill().gap(3).children(|ui| {
                ui.text("作者").text_sm().muted();
                ui.text(self.name).w_fill().truncate().font_semibold();
                if let Some(email) = self.email {
                    ui.text(email).w_fill().truncate().text_sm().muted();
                }
            });

            if let Some(email) = self.email
                && ui
                    .button("复制邮箱")
                    .icon(IconName::Copy)
                    .outline()
                    .small()
                    .clicked()
            {
                ui.copy_text(email);
                ui.toast("邮箱已复制");
            }
        });
    }
}

fn render_version(ui: &mut Ui<'_>) {
    ui.row()
        .w_fill()
        .items_center()
        .justify_between()
        .gap(16)
        .children(|ui| {
            ui.column().gap(6).children(|ui| {
                ui.heading("PVF / NPK 资源编辑器");
                ui.row().items_center().gap(6).children(|ui| {
                    ui.text("版本").text_sm().muted();
                    ui.text(env!("CARGO_PKG_VERSION")).text_sm().font_medium();
                });
            });
            if let Some(revision) = option_env!("ARAD_FORGE_GIT_REVISION") {
                ui.column().max_w(170).items_end().gap(4).children(|ui| {
                    ui.row().items_center().gap(6).children(|ui| {
                        ui.text("构建").text_sm().muted();
                        ui.text(revision).text_sm().mono().font_medium();
                    });
                    if let Some(branch) = option_env!("ARAD_FORGE_GIT_BRANCH") {
                        ui.text(branch).text_sm().muted().truncate();
                    }
                });
            }
        });
}

impl AradForgeApp {
    pub(crate) fn render_about_dialog(&mut self, ui: &mut Ui<'_>) {
        if std::mem::take(&mut self.dialogs.pending_open_about) {
            ui.open_dialog("about");
        }
        let closed = ui.dialog("about").title("关于 AradForge").children(|ui| {
            ui.column().w_fill().gap(16).children(|ui| {
                render_version(ui);
                if let Some(author) = AboutAuthor::embedded() {
                    author.render(ui);
                }
                ui.separator();
                ui.row()
                    .w_fill()
                    .items_center()
                    .justify_between()
                    .gap(12)
                    .children(|ui| {
                        ui.column().gap(4).children(|ui| {
                            ui.row().items_center().gap(6).children(|ui| {
                                ui.text("特别感谢").text_sm().muted();
                                ui.text("拾君").text_sm().font_semibold();
                            });
                            ui.text("感谢你使用 AradForge！").text_sm().muted();
                        });
                        ui.button("关闭").outline().clicked()
                    })
            })
        });
        if closed == Some(true) {
            ui.close_dialog("about");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::AboutAuthor;

    #[test]
    fn author_profile_handles_bom_missing_fields_and_invalid_assets() {
        let profile = "\u{feff} Author \r\n contact@example.invalid \r\n";
        let author = AboutAuthor::from_assets(profile.as_bytes(), b"invalid image").unwrap();
        assert_eq!(author.name, "Author");
        assert_eq!(author.email, Some("contact@example.invalid"));
        assert!(author.avatar.is_none());

        let author = AboutAuthor::from_assets(b"Author\n", b"").unwrap();
        assert!(author.email.is_none());
        for invalid in [b"".as_slice(), b"\xff", b" \ncontact@example.invalid"] {
            assert!(AboutAuthor::from_assets(invalid, b"").is_none());
        }
    }
}

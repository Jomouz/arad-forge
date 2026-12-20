// SPDX-License-Identifier: GPL-3.0-only
//! Multi-theme design system calibrated to Zed (`One Light` / `One Dark`),
//! VS Code (`Light Modern` / `Dark Modern`), and Catppuccin (`Latte` / `Mocha`).
//!
//! Each theme pairs a three-step surface elevation ladder (panel surface -> editor canvas -> muted controls)
//! with matching syntax token colors so light themes stay restful and dark themes stay crisp.

use cpui::{Color, Theme};

use crate::core::script::syntax::TokenKind;

/// Built-in IDE color themes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub enum ThemeId {
    /// Zed One Light — cool gray chrome and an off-white editor canvas.
    #[default]
    ZedOneLight,
    /// VS Code Light Modern — crisp `#F8F8F8` chrome with `#FFFFFF` editor canvas and `#005FB8` accent.
    VsCodeLight,
    /// Catppuccin Latte — warm pastel `#E6E9EF` mantle with `#EFF1F5` base canvas.
    CatppuccinLatte,
    /// Zed One Dark — refined slate `#2F343E` chrome with `#282C33` editor canvas.
    ZedOneDark,
    /// VS Code Dark Modern — neutral `#181818` chrome with `#1F1F1F` editor canvas and `#0078D4` accent.
    VsCodeDark,
    /// Catppuccin Mocha — velvet `#181825` mantle with `#1E1E2E` base canvas.
    CatppuccinMocha,
}

impl ThemeId {
    pub const ALL: [ThemeId; 6] = [
        Self::ZedOneLight,
        Self::VsCodeLight,
        Self::CatppuccinLatte,
        Self::ZedOneDark,
        Self::VsCodeDark,
        Self::CatppuccinMocha,
    ];

    pub const SELECT_OPTIONS: [(usize, &'static str); 6] = [
        (0, "Zed 浅色"),
        (1, "VS Code 浅色"),
        (2, "Catppuccin 浅色"),
        (3, "Zed 深色"),
        (4, "VS Code 深色"),
        (5, "Catppuccin 深色"),
    ];

    pub fn index(self) -> usize {
        match self {
            Self::ZedOneLight => 0,
            Self::VsCodeLight => 1,
            Self::CatppuccinLatte => 2,
            Self::ZedOneDark => 3,
            Self::VsCodeDark => 4,
            Self::CatppuccinMocha => 5,
        }
    }

    pub fn from_index(idx: usize) -> Self {
        Self::ALL.get(idx).copied().unwrap_or_default()
    }

    pub fn id_str(self) -> &'static str {
        match self {
            Self::ZedOneLight => "zed-one-light",
            Self::VsCodeLight => "vscode-light",
            Self::CatppuccinLatte => "catppuccin-latte",
            Self::ZedOneDark => "zed-one-dark",
            Self::VsCodeDark => "vscode-dark",
            Self::CatppuccinMocha => "catppuccin-mocha",
        }
    }

    pub fn from_id_str(s: &str) -> Self {
        match s.trim() {
            "vscode-light" => Self::VsCodeLight,
            "catppuccin-latte" => Self::CatppuccinLatte,
            "zed-one-dark" => Self::ZedOneDark,
            "vscode-dark" => Self::VsCodeDark,
            "catppuccin-mocha" => Self::CatppuccinMocha,
            _ => Self::ZedOneLight,
        }
    }

    pub fn display_name(self) -> &'static str {
        match self {
            Self::ZedOneLight => "Zed One Light（浅色）",
            Self::VsCodeLight => "VS Code Light Modern（浅色）",
            Self::CatppuccinLatte => "Catppuccin Latte（浅色）",
            Self::ZedOneDark => "Zed One Dark（深色）",
            Self::VsCodeDark => "VS Code Dark Modern（深色）",
            Self::CatppuccinMocha => "Catppuccin Mocha（深色）",
        }
    }

    pub fn is_dark(self) -> bool {
        matches!(
            self,
            Self::ZedOneDark | Self::VsCodeDark | Self::CatppuccinMocha
        )
    }

    /// Toggles between the matching light/dark counterpart within the same theme family.
    pub fn toggle_polarity(self) -> Self {
        match self {
            Self::ZedOneLight => Self::ZedOneDark,
            Self::ZedOneDark => Self::ZedOneLight,
            Self::VsCodeLight => Self::VsCodeDark,
            Self::VsCodeDark => Self::VsCodeLight,
            Self::CatppuccinLatte => Self::CatppuccinMocha,
            Self::CatppuccinMocha => Self::CatppuccinLatte,
        }
    }

    /// Builds the full CPUI `Theme` using calibrated official surface/border/accent tokens.
    pub fn cpui_theme(self, compact: bool) -> Theme {
        let base = match self {
            Self::ZedOneLight => Theme {
                background: Color::hex(0xFAFAFA),
                foreground: Color::hex(0x383A41),
                surface: Color::hex(0xF1F2F5),
                muted: Color::hex(0xE8EAF0),
                muted_foreground: Color::hex(0x626773),
                border: Color::hex(0xDADEE6),
                border_strong: Color::hex(0xBFC0C4),
                accent: Color::hex(0x485FC4),
                accent_hover: Color::hex(0x3D53B5),
                accent_active: Color::hex(0x33479E),
                accent_foreground: Color::hex(0xFFFFFF),
                secondary: Color::hex(0xE4E7F0),
                secondary_foreground: Color::hex(0x383A41),
                danger: Color::hex(0xD32F2F),
                danger_hover: Color::hex(0xB71C1C),
                danger_active: Color::hex(0x9A1616),
                danger_foreground: Color::hex(0xFFFFFF),
                success: Color::hex(0x3D8C40),
                success_foreground: Color::hex(0xFFFFFF),
                warning: Color::hex(0xB56A00),
                warning_foreground: Color::hex(0xFFFFFF),
                ring: Color::hex(0x485FC4).alpha(0.32),
                shadow: Color::hex(0x000000).alpha(0.08),
                scrim: Color::hex(0x000000).alpha(0.28),
                tooltip: Color::hex(0x2F343E),
                tooltip_foreground: Color::hex(0xFAFAFA),
                selection: Color::hex(0x485FC4).alpha(0.22),
                ..Theme::light().with_radius(5.0)
            },
            Self::VsCodeLight => Theme {
                background: Color::hex(0xFFFFFF),
                foreground: Color::hex(0x3B3B3B),
                surface: Color::hex(0xF8F8F8),
                muted: Color::hex(0xEDEDED),
                muted_foreground: Color::hex(0x6E7681),
                border: Color::hex(0xE5E5E5),
                border_strong: Color::hex(0xCCCCCC),
                accent: Color::hex(0x005FB8),
                accent_hover: Color::hex(0x02509A),
                accent_active: Color::hex(0x003F7A),
                accent_foreground: Color::hex(0xFFFFFF),
                secondary: Color::hex(0xE8E8E8),
                secondary_foreground: Color::hex(0x1F1F1F),
                danger: Color::hex(0xD32F2F),
                danger_hover: Color::hex(0xB71C1C),
                danger_active: Color::hex(0x9A1616),
                danger_foreground: Color::hex(0xFFFFFF),
                success: Color::hex(0x1A7F37),
                success_foreground: Color::hex(0xFFFFFF),
                warning: Color::hex(0xBF8700),
                warning_foreground: Color::hex(0xFFFFFF),
                ring: Color::hex(0x005FB8).alpha(0.28),
                shadow: Color::hex(0x000000).alpha(0.07),
                scrim: Color::hex(0x000000).alpha(0.28),
                tooltip: Color::hex(0x252526),
                tooltip_foreground: Color::hex(0xF8F8F8),
                selection: Color::hex(0xADD6FF).alpha(0.65),
                ..Theme::light().with_radius(5.0)
            },
            Self::CatppuccinLatte => Theme {
                background: Color::hex(0xEFF1F5),
                foreground: Color::hex(0x4C4F69),
                surface: Color::hex(0xE6E9EF),
                muted: Color::hex(0xDCE0E8),
                muted_foreground: Color::hex(0x6C6F85),
                border: Color::hex(0xCCD0DA),
                border_strong: Color::hex(0xBCC0CC),
                accent: Color::hex(0x1E66F5),
                accent_hover: Color::hex(0x1455D8),
                accent_active: Color::hex(0x0F46B5),
                accent_foreground: Color::hex(0xFFFFFF),
                secondary: Color::hex(0xD6DAE4),
                secondary_foreground: Color::hex(0x4C4F69),
                danger: Color::hex(0xD20F39),
                danger_hover: Color::hex(0xB50C31),
                danger_active: Color::hex(0x980A29),
                danger_foreground: Color::hex(0xFFFFFF),
                success: Color::hex(0x40A02B),
                success_foreground: Color::hex(0xFFFFFF),
                warning: Color::hex(0xDF8E1D),
                warning_foreground: Color::hex(0xFFFFFF),
                ring: Color::hex(0x1E66F5).alpha(0.30),
                shadow: Color::hex(0x4C4F69).alpha(0.10),
                scrim: Color::hex(0x11111B).alpha(0.30),
                tooltip: Color::hex(0x4C4F69),
                tooltip_foreground: Color::hex(0xEFF1F5),
                selection: Color::hex(0x1E66F5).alpha(0.20),
                ..Theme::light().with_radius(5.0)
            },
            Self::ZedOneDark => Theme {
                background: Color::hex(0x282C33),
                foreground: Color::hex(0xDCE0E5),
                surface: Color::hex(0x2F343E),
                muted: Color::hex(0x363C46),
                muted_foreground: Color::hex(0xA0A8B5),
                border: Color::hex(0x3E4451),
                border_strong: Color::hex(0x525A69),
                accent: Color::hex(0x74ADE8),
                accent_hover: Color::hex(0x8BBEF0),
                accent_active: Color::hex(0x5A96D6),
                accent_foreground: Color::hex(0x161A20),
                secondary: Color::hex(0x3B414D),
                secondary_foreground: Color::hex(0xDCE0E5),
                danger: Color::hex(0xE06C75),
                danger_hover: Color::hex(0xEB838B),
                danger_active: Color::hex(0xC9545D),
                danger_foreground: Color::hex(0x1C1F26),
                success: Color::hex(0x98C379),
                success_foreground: Color::hex(0x1A2218),
                warning: Color::hex(0xE5C07B),
                warning_foreground: Color::hex(0x262015),
                ring: Color::hex(0x74ADE8).alpha(0.38),
                shadow: Color::hex(0x000000).alpha(0.36),
                scrim: Color::hex(0x000000).alpha(0.55),
                tooltip: Color::hex(0xDCE0E5),
                tooltip_foreground: Color::hex(0x21252B),
                selection: Color::hex(0x74ADE8).alpha(0.30),
                ..Theme::dark().with_radius(5.0)
            },
            Self::VsCodeDark => Theme {
                background: Color::hex(0x1F1F1F),
                foreground: Color::hex(0xCCCCCC),
                surface: Color::hex(0x181818),
                muted: Color::hex(0x262626),
                muted_foreground: Color::hex(0x8B949E),
                border: Color::hex(0x2B2B2B),
                border_strong: Color::hex(0x454545),
                accent: Color::hex(0x0078D4),
                accent_hover: Color::hex(0x006BBC),
                accent_active: Color::hex(0x0063B1),
                accent_foreground: Color::hex(0xFFFFFF),
                secondary: Color::hex(0x2D2D2D),
                secondary_foreground: Color::hex(0xCCCCCC),
                danger: Color::hex(0xF14C4C),
                danger_hover: Color::hex(0xF66A6A),
                danger_active: Color::hex(0xD83B3B),
                danger_foreground: Color::hex(0xFFFFFF),
                success: Color::hex(0x3FB950),
                success_foreground: Color::hex(0x0D1B10),
                warning: Color::hex(0xCCA700),
                warning_foreground: Color::hex(0x1F1A00),
                ring: Color::hex(0x0078D4).alpha(0.42),
                shadow: Color::hex(0x000000).alpha(0.42),
                scrim: Color::hex(0x000000).alpha(0.58),
                tooltip: Color::hex(0xCCCCCC),
                tooltip_foreground: Color::hex(0x181818),
                selection: Color::hex(0x264F78).alpha(0.85),
                ..Theme::dark().with_radius(5.0)
            },
            Self::CatppuccinMocha => Theme {
                background: Color::hex(0x1E1E2E),
                foreground: Color::hex(0xCDD6F4),
                surface: Color::hex(0x181825),
                muted: Color::hex(0x26273A),
                muted_foreground: Color::hex(0x9399B2),
                border: Color::hex(0x313244),
                border_strong: Color::hex(0x45475A),
                accent: Color::hex(0x89B4FA),
                accent_hover: Color::hex(0xA1C4FC),
                accent_active: Color::hex(0x6C9DF4),
                accent_foreground: Color::hex(0x11111B),
                secondary: Color::hex(0x313244),
                secondary_foreground: Color::hex(0xCDD6F4),
                danger: Color::hex(0xF38BA8),
                danger_hover: Color::hex(0xF6A2BA),
                danger_active: Color::hex(0xE26C8E),
                danger_foreground: Color::hex(0x11111B),
                success: Color::hex(0xA6E3A1),
                success_foreground: Color::hex(0x11111B),
                warning: Color::hex(0xF9E2AF),
                warning_foreground: Color::hex(0x11111B),
                ring: Color::hex(0x89B4FA).alpha(0.38),
                shadow: Color::hex(0x000000).alpha(0.40),
                scrim: Color::hex(0x11111B).alpha(0.60),
                tooltip: Color::hex(0xCDD6F4),
                tooltip_foreground: Color::hex(0x11111B),
                selection: Color::hex(0x89B4FA).alpha(0.28),
                ..Theme::dark().with_radius(5.0)
            },
        };
        let base = Theme {
            font_size: 14.0,
            font_size_sm: 12.0,
            font_size_heading: 17.0,
            font_size_title: 22.0,
            ..base
        };
        if compact { base.compact() } else { base }
    }

    /// Returns the matching editor canvas + syntax palette for this theme.
    pub fn editor_palette(self, th: &Theme) -> EditorPalette {
        let (tag, str_c, link, number, comment, header, active_line, gutter_bg, inlay_fg) =
            match self {
                Self::ZedOneLight => (
                    Color::hex(0x305FC7),
                    Color::hex(0x347A3B),
                    Color::hex(0xA626A4),
                    Color::hex(0x986801),
                    Color::hex(0x686D79),
                    Color::hex(0x91600C),
                    Color::hex(0xEBEBEC).alpha(0.75),
                    Color::hex(0xF5F5F6),
                    Color::hex(0x6C707C),
                ),
                Self::VsCodeLight => (
                    Color::hex(0x0451A5),
                    Color::hex(0xA31515),
                    Color::hex(0xAF00DB),
                    Color::hex(0x098658),
                    Color::hex(0x008000),
                    Color::hex(0x795E26),
                    Color::hex(0xF3F6FA),
                    Color::hex(0xFAFAFA),
                    Color::hex(0x858E99),
                ),
                Self::CatppuccinLatte => (
                    Color::hex(0x1E66F5),
                    Color::hex(0x40A02B),
                    Color::hex(0x8839EF),
                    Color::hex(0xFE640B),
                    Color::hex(0x8C8FA1),
                    Color::hex(0xDF8E1D),
                    Color::hex(0xE6E9EF).alpha(0.85),
                    Color::hex(0xE9ECF2),
                    Color::hex(0x7C7F93),
                ),
                Self::ZedOneDark => (
                    Color::hex(0x61AFEF),
                    Color::hex(0x98C379),
                    Color::hex(0xC678DD),
                    Color::hex(0xD19A66),
                    Color::hex(0x979FAE),
                    Color::hex(0xE5C07B),
                    Color::hex(0x323844),
                    Color::hex(0x282C33),
                    Color::hex(0x9AA3B2),
                ),
                Self::VsCodeDark => (
                    Color::hex(0x569CD6),
                    Color::hex(0xCE9178),
                    Color::hex(0xC586C0),
                    Color::hex(0xB5CEA8),
                    Color::hex(0x6A9955),
                    Color::hex(0xDCDCAA),
                    Color::hex(0x282828),
                    Color::hex(0x1F1F1F),
                    Color::hex(0x7A828C),
                ),
                Self::CatppuccinMocha => (
                    Color::hex(0x89B4FA),
                    Color::hex(0xA6E3A1),
                    Color::hex(0xCBA6F7),
                    Color::hex(0xFAB387),
                    Color::hex(0x6C7086),
                    Color::hex(0xF9E2AF),
                    Color::hex(0x2A2B3C),
                    Color::hex(0x1E1E2E),
                    Color::hex(0x7F849C),
                ),
            };

        let is_dark = self.is_dark();
        EditorPalette {
            bg: th.background,
            gutter_bg,
            surface: if is_dark {
                th.surface
            } else {
                Color::hex(0xFFFFFF)
            },
            border: th.border,
            fg: th.foreground,
            muted: th.muted_foreground,
            accent: th.accent,
            warn: th.warning,
            danger: th.danger,
            active_line,
            selection: th.selection,
            inlay_fg,
            card_shadow: Color::hex(0x000000).alpha(if is_dark { 0.36 } else { 0.12 }),
            pill_primary_bg: th.accent.alpha(if is_dark { 0.22 } else { 0.13 }),
            pill_secondary_bg: th.foreground.alpha(if is_dark { 0.10 } else { 0.06 }),
            minimap_bg: th.surface,
            minimap_viewport: th.foreground.alpha(if is_dark { 0.12 } else { 0.09 }),
            tok_tag: tag,
            tok_close_tag: tag.alpha(0.75),
            tok_str: str_c,
            tok_link: link,
            tok_number: number,
            tok_comment: comment,
            tok_header: header,
        }
    }
}

/// Resolved color tokens for a single editor paint pass.
#[derive(Clone, Copy)]
pub struct EditorPalette {
    pub bg: Color,
    pub gutter_bg: Color,
    pub surface: Color,
    pub border: Color,
    pub fg: Color,
    pub muted: Color,
    pub accent: Color,
    pub warn: Color,
    pub danger: Color,
    pub active_line: Color,
    pub selection: Color,
    pub inlay_fg: Color,
    pub card_shadow: Color,
    pub pill_primary_bg: Color,
    pub pill_secondary_bg: Color,
    pub minimap_bg: Color,
    pub minimap_viewport: Color,
    pub tok_tag: Color,
    pub tok_close_tag: Color,
    pub tok_str: Color,
    pub tok_link: Color,
    pub tok_number: Color,
    pub tok_comment: Color,
    pub tok_header: Color,
}

impl EditorPalette {
    pub fn token(self, kind: TokenKind) -> Color {
        match kind {
            TokenKind::Tag => self.tok_tag,
            TokenKind::CloseTag => self.tok_close_tag,
            TokenKind::Str => self.tok_str,
            TokenKind::Link => self.tok_link,
            TokenKind::Number => self.tok_number,
            TokenKind::Comment => self.tok_comment,
            TokenKind::Header => self.tok_header,
            TokenKind::Text => self.fg,
        }
    }
}

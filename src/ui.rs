// SPDX-License-Identifier: GPL-3.0-only
//! CPUI frontend: rendering, input, native dialogs and desktop-specific background work.
//! - `theme`: 6 calibrated Zed / VS Code / Catppuccin themes & editor palettes
//! - `keymap`: global shortcut bindings
//! - `widgets`: reusable UI widgets (`CodeEditor`)
//! - `views`: workbench panels (`toolbar`, `explorer`, `workspace`, `inspector`)
//! - `shell`: `AradForgeApp` connects `WorkspaceSession` and `JobRunner` to CPUI

mod branding;
pub mod keymap;
pub mod shell;
pub mod theme;
pub mod views;
pub mod widgets;

pub use branding::app_icon;
pub use keymap::{Command, KEYMAP_BINDINGS, default_keymap};
pub use shell::AradForgeApp;
pub use theme::{EditorPalette, ThemeId};

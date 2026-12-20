// SPDX-License-Identifier: GPL-3.0-only
use arad_forge::service::diagnostics::Diagnostics;
use arad_forge::ui::{AradForgeApp, app_icon, default_keymap};
use cpui::Options;

pub fn run() -> Result<(), Box<dyn std::error::Error>> {
    #[cfg(windows)]
    detach_console();

    let diagnostics = Diagnostics::production();
    diagnostics.install_panic_hook();
    diagnostics.started("gui");
    let app = AradForgeApp::with_diagnostics(diagnostics.clone());
    let initial_theme = app.current_cpui_theme();
    let options = Options::new("AradForge")
        .app_id("org.aradforge.app")
        .icon(app_icon().clone())
        .size(app.prefs.window_size.0, app.prefs.window_size.1)
        .maximized(app.prefs.maximized)
        .min_size(960, 620)
        .decorations(false)
        .centered()
        .theme(initial_theme)
        .keymap(default_keymap());

    let result = cpui::run(options, app);
    diagnostics.finished(result.is_ok());
    result?;
    Ok(())
}

#[cfg(windows)]
fn detach_console() {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn FreeConsole() -> i32;
    }

    // SAFETY: this API only detaches the console from the calling process.
    unsafe { FreeConsole() };
}

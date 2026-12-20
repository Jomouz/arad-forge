// SPDX-License-Identifier: GPL-3.0-only
//! Windows only: `native_startup <archive.pvf> [ImagePacks2]`. Opens one real window.
//! Times are microseconds from entry to main, not from OS process creation. `queue`,
//! `read`, `index_wall`, `handoff`, `install`, `mount` and `dwm_wait` are durations.
//!
//! CPUI 0.4.0: Context::run_passes can call ui many times per frame. Only the
//! install frame declares a no-op paint marker. On the opaque Win32 window path,
//! when a frame reaches the presenter, it calls paint, softbuffer
//! present[_with_damage] and GdiFlush, in that order. Runner delivers the wake
//! in App::update outside View::frame. The interval paint..submit_upper brackets
//! the attempt. BitBlt results are unavailable, and event dispatch can widen the bound.
//! If another frame starts before update, its entry gives an earlier upper
//! bound and `intervening_frame=1`. DwmFlush still runs in update.
//! DwmFlush is a separate synchronization point, not per-window presentation or
//! physical scanout. Recheck these assumptions when upgrading CPUI.

#[cfg(not(windows))]
fn main() -> Result<(), &'static str> {
    Err("native_startup requires a Windows desktop")
}

#[cfg(windows)]
fn main() -> Result<(), &'static str> {
    native::run(std::time::Instant::now())
}

#[cfg(windows)]
mod native {
    use std::{
        cell::OnceCell,
        env,
        path::{Path, PathBuf},
        rc::Rc,
        time::{Duration, Instant},
    };

    use arad_forge::{
        core::archive::Source,
        service::UserPrefs,
        ui::{AradForgeApp, app_icon, default_keymap},
    };
    use cpui::{
        App, AppControl, Frame, Options, Place, Rect, Ui, Window,
        raw_window_handle::{HasWindowHandle, RawWindowHandle},
    };
    use windows_sys::Win32::{
        Foundation::HWND,
        Graphics::Dwm::DwmFlush,
        UI::WindowsAndMessaging::{IsIconic, IsWindowVisible},
    };

    const USAGE: &str = "usage: native_startup <archive.pvf> [ImagePacks2]";
    const MARKER: u32 = u32::MAX;

    fn isolate_settings() -> Result<(), &'static str> {
        // Even new_ephemeral calls TagStore::load, including an optional exe-side
        // override and a legacy APPDATA file. Refuse overrides; don't move them.
        let exe = env::current_exe().map_err(|_| "cannot locate probe executable")?;
        if !matches!(
            exe.with_file_name("tag_comments.tsv").try_exists(),
            Ok(false)
        ) {
            return Err("use a probe directory without a tag_comments.tsv override");
        }
        // SAFETY: Windows only, in this standalone process before starting any
        // threads. Neither the caller's environment nor the registry is changed.
        unsafe {
            env::remove_var("APPDATA");
            env::set_var("ARAD_FORGE_NPK_CACHE_DISABLE", "1");
        }
        Ok(())
    }

    pub(super) fn run(start: Instant) -> Result<(), &'static str> {
        let mut args = env::args_os().skip(1).map(PathBuf::from);
        let pvf = args.next().ok_or(USAGE)?;
        let packs = args.next();
        if args.next().is_some()
            || !pvf
                .extension()
                .is_some_and(|s| s.eq_ignore_ascii_case("pvf"))
        {
            return Err(USAGE);
        }
        if !pvf.is_file() || packs.as_ref().is_some_and(|dir| !dir.is_dir()) {
            return Err("expected a readable PVF file and optionally an ImagePacks2 directory");
        }
        isolate_settings()?;
        // A blocked event loop or DwmFlush cannot service a UI timeout. This
        // watchdog lives only for the lifetime of this one-shot probe process.
        std::thread::spawn(|| {
            std::thread::sleep(Duration::from_secs(30));
            eprintln!("native_startup timed out after 30 s");
            std::process::exit(1);
        });

        let mut app = AradForgeApp::with_prefs(UserPrefs {
            mcp_enabled: false,
            window_size: (1280.0, 800.0),
            ..Default::default()
        });
        app.session.configured_image_packs = packs.clone();
        let options = Options::new("AradForge - native startup probe")
            .app_id("org.aradforge.native-startup")
            .icon(app_icon().clone())
            .size(app.prefs.window_size.0, app.prefs.window_size.1)
            .min_size(960, 620)
            .decorations(false)
            .centered()
            .focused(false)
            .skip_taskbar(true)
            .click_through(true)
            .theme(app.current_cpui_theme())
            .keymap(default_keymap());
        let result = Rc::new(OnceCell::new());
        let queued = Instant::now();
        app.queue_initial_open(pvf.clone());
        let probe = Probe {
            app,
            start,
            queued,
            pvf,
            first_ui: None,
            installed: None,
            result: Rc::clone(&result),
        };
        cpui::run(options, probe).map_err(|_| "native CPUI run failed")?;
        match result.get() {
            Some(Ok(sample)) => sample.report(packs.as_deref()),
            Some(Err(error)) => Err(error),
            None => Err("window closed before measurement"),
        }
    }

    struct Sample {
        metrics: String,
        mounted_root: Option<PathBuf>,
        hr: i32,
    }

    impl Sample {
        fn report(&self, requested: Option<&Path>) -> Result<(), &'static str> {
            if let Some(expected) = requested {
                let actual = self
                    .mounted_root
                    .as_deref()
                    .ok_or("ImagePacks2 was not mounted")?;
                if actual
                    .canonicalize()
                    .map_err(|_| "cannot verify mounted directory")?
                    != expected
                        .canonicalize()
                        .map_err(|_| "cannot verify requested directory")?
                {
                    return Err("another ImagePacks2 was auto-mounted");
                }
            }
            let synced = self.hr == 0;
            println!(
                "{} dwm_hr=0x{:08X} dwm_sync={synced}",
                self.metrics, self.hr
            );
            if !synced {
                return Err("DwmFlush did not return S_OK; no DWM synchronization established");
            }
            Ok(())
        }
    }

    #[derive(Default)]
    struct Marker {
        tick: Duration,
        paint: Option<Instant>,
        next_frame: Option<Instant>,
    }

    impl Marker {
        // Context::begin samples time once; resume keeps it across UI passes.
        fn declare(&mut self, tick: Duration, entered: Instant) -> bool {
            if tick != self.tick || self.paint.is_some() {
                self.next_frame.get_or_insert(entered);
            }
            self.next_frame.is_none()
        }

        fn painted(&mut self, at: Instant) {
            if self.next_frame.is_none() {
                self.paint.get_or_insert(at);
            }
        }

        fn bounds(&self, update: Instant) -> Result<(Instant, Instant), &'static str> {
            let paint = self
                .paint
                .ok_or("install frame did not reach native paint")?;
            Ok((paint, self.next_frame.unwrap_or(update)))
        }
    }

    struct InstallFrame {
        marker: Marker,
        job_id: u64,
        ui_return: Instant,
        hwnd: HWND,
        size: (f32, f32),
        scale: f32,
    }

    struct Probe {
        app: AradForgeApp,
        start: Instant,
        queued: Instant,
        pvf: PathBuf,
        first_ui: Option<Instant>,
        installed: Option<InstallFrame>,
        result: Rc<OnceCell<Result<Sample, &'static str>>>,
    }

    impl Probe {
        fn pass(&mut self, ui: &mut Ui<'_>) -> Result<(), &'static str> {
            let entered = Instant::now();
            self.first_ui.get_or_insert(entered);
            if ui.window() != Window::MAIN || ui.window_focused() {
                return Err("unexpected window or focus; discarding sample");
            }
            self.app.ui(ui);
            if self.installed.is_none() {
                if self.app.jobs.is_opening() {
                    return Ok(());
                }
                let ui_return = Instant::now();
                let profile = self.app.session.open_profile;
                let job_id = profile
                    .and_then(|p| p.job_id)
                    .ok_or("asynchronous PVF open failed")?;
                let Ok(RawWindowHandle::Win32(handle)) = ui.window_handle().map(|h| h.as_raw())
                else {
                    return Err("no native Win32 handle");
                };
                self.installed = Some(InstallFrame {
                    marker: Marker {
                        tick: ui.elapsed(),
                        ..Default::default()
                    },
                    job_id,
                    ui_return,
                    hwnd: handle.hwnd.get() as HWND,
                    size: ui.window_size(),
                    scale: ui.scale_factor(),
                });
                // Wake even on a skipped draw so we can reject it, not silently
                // count a later frame's paint as the first one.
                ui.waker().wake();
            }
            if let Some(f) = &mut self.installed
                && f.marker.declare(ui.elapsed(), entered)
            {
                ui.overlay(Place::At(8.0, 8.0)).children(|ui| {
                    ui.custom_area(MARKER, 1, 1).pointer_events_none();
                });
            }
            Ok(())
        }
    }

    impl App for Probe {
        fn ui(&mut self, ui: &mut Ui<'_>) {
            if self.result.get().is_some() {
                ui.quit();
            } else if let Err(error) = self.pass(ui) {
                let _ = self.result.set(Err(error));
                ui.quit();
            }
        }

        fn paint(&mut self, tag: u32, frame: &mut Frame<'_>, rect: Rect) {
            if tag == MARKER {
                if let Some(f) = &mut self.installed {
                    f.marker.painted(Instant::now());
                }
            } else {
                self.app.paint(tag, frame, rect);
            }
        }

        fn update(&mut self, control: &mut AppControl<'_>) {
            if self.result.get().is_some() || !control.is_window_visible(Window::MAIN) {
                control.quit();
            } else if let Some(f) = &self.installed {
                self.result.get_or_init(|| self.measure(f, Instant::now()));
                control.quit();
            } else {
                self.app.update(control);
            }
        }
        // Keep App's default close_requested: don't enter the desktop's save-on-close path.
    }

    impl Probe {
        fn measure(&self, f: &InstallFrame, update: Instant) -> Result<Sample, &'static str> {
            let (paint, upper) = f.marker.bounds(update)?;
            // SAFETY: CPUI still owns this main window on this thread. Only query
            // the handle supplied by this probe's own Ui, never another window.
            if unsafe { IsWindowVisible(f.hwnd) == 0 || IsIconic(f.hwnd) != 0 } {
                return Err("probe window is hidden or minimized");
            }
            let before = Instant::now();
            // SAFETY: no arguments; called after native paint and frame return.
            let hr = unsafe { DwmFlush() };
            let after = Instant::now();

            let session = &self.app.session;
            let source = session.source.as_ref().ok_or("missing installed source")?;
            let source = source.read().map_err(|_| "source unavailable")?;
            if source.source_path() != Some(&self.pvf) {
                return Err("installed archive differs from the request");
            }
            let kind = match &*source {
                Source::Classic(_) => "classic",
                Source::Legacy(_) => "legacy",
                Source::Protected(_) => "protected",
                Source::Nkpi(_) => "nkpi",
                Source::Npk(_) => return Err("expected a PVF, not an NPK"),
            };
            let p = session
                .open_profile
                .filter(|p| p.job_id == Some(f.job_id))
                .ok_or("installed job changed before update")?;
            let packs = session.media.packs();
            let us = |t: Instant| t.duration_since(self.start).as_micros();
            let metrics = format!(
                concat!(
                    "mode=native_win32 unit=us origin=main kind={} files={} mounted={} width={} height={} scale={} ",
                    "queued={} first_ui={} job_start={} installed_ui={} paint={} submit_upper={} ",
                    "intervening_frame={} dwm_call={} dwm_return={} dwm_wait={} ",
                    "queue={} read={} index_wall={} handoff={} install={} mount={}"
                ),
                kind,
                source.file_count(),
                packs.map_or(0, |lib| lib.npk_count()),
                f.size.0,
                f.size.1,
                f.scale,
                us(self.queued),
                us(self.first_ui.ok_or("missing first UI")?),
                us(p.started),
                us(f.ui_return),
                us(paint),
                us(upper),
                u8::from(f.marker.next_frame.is_some()),
                us(before),
                us(after),
                (after - before).as_micros(),
                p.queue.as_micros(),
                p.read.as_micros(),
                p.index_wall.as_micros(),
                p.handoff.as_micros(),
                p.install.as_micros(),
                p.mount.as_micros(),
            );
            Ok(Sample {
                metrics,
                mounted_root: packs.map(|lib| lib.root().to_owned()),
                hr,
            })
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn multiple_ui_passes_are_not_post_frame_signals() {
            let t = Instant::now();
            let mut marker = Marker::default();
            assert!(marker.declare(Duration::ZERO, t));
            assert!(marker.declare(Duration::ZERO, t + Duration::from_millis(1)));
            assert!(marker.bounds(t + Duration::from_millis(2)).is_err());
            let paint = t + Duration::from_millis(3);
            marker.painted(paint);
            marker.painted(t + Duration::from_millis(4));
            let update = t + Duration::from_millis(5);
            assert_eq!(marker.bounds(update), Ok((paint, update)));
        }

        #[test]
        fn a_later_paint_cannot_rescue_a_skipped_install_frame() {
            let t = Instant::now();
            let mut marker = Marker::default();
            assert!(marker.declare(Duration::ZERO, t));
            let next = Duration::from_millis(16);
            assert!(!marker.declare(next, t + next));
            marker.painted(t + next);
            assert!(marker.bounds(t + next).is_err());
        }

        #[test]
        fn earlier_redraw_tightens_the_upper_bound_only_once() {
            let t = Instant::now();
            let mut marker = Marker::default();
            marker.painted(t);
            let dt = Duration::from_millis(16);
            assert!(!marker.declare(dt, t + dt));
            assert!(!marker.declare(dt * 2, t + dt * 2));
            assert_eq!(marker.bounds(t + dt * 3), Ok((t, t + dt)));
        }

        #[test]
        fn only_s_ok_counts_as_a_dwm_sync() {
            let sample = |hr| Sample {
                metrics: String::new(),
                mounted_root: None,
                hr,
            };
            assert!(sample(0).report(None).is_ok());
            assert!(sample(1).report(None).is_err());
            assert!(sample(-1).report(None).is_err());
            assert!(sample(0).report(Some(Path::new("ImagePacks2"))).is_err());
        }
    }
}

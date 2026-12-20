// SPDX-License-Identifier: GPL-3.0-only
//! Human feedback for command-line work. Never write to the result/protocol stream.

use std::fmt::Display;
use std::io::{self, IsTerminal, Write};
use std::sync::mpsc;
use std::time::{Duration, Instant};

pub const PROGRESS_HELP: &str = "--progress  强制在标准错误显示进度（包括管道和 JSON 输出）";
pub const QUIET_HELP: &str = "--quiet  关闭进度提示，保留结果和错误";
#[cfg(windows)]
pub const EOF_KEYS: &str = "在新行按 Ctrl+Z 再回车";
#[cfg(not(windows))]
pub const EOF_KEYS: &str = "在新行按 Ctrl+D";

/// Keep examples short in the executable directory, but usable from other directories too.
fn executable() -> String {
    let Ok(exe) = std::env::current_exe() else {
        return "arad-forge".to_owned();
    };
    if let Some(name) = exe.file_name()
        && std::env::current_dir().ok().as_deref() == exe.parent()
    {
        return std::path::Path::new(".")
            .join(name)
            .to_string_lossy()
            .into_owned();
    }
    exe.to_string_lossy().into_owned()
}

pub fn powershell_command() -> String {
    format!("& {}", shell_quote(&executable(), true))
}

/// Never interpolate an archive-provided path as unquoted shell syntax.
pub fn quote(value: &str) -> String {
    shell_quote(value, cfg!(windows))
}

fn shell_quote(value: &str, powershell: bool) -> String {
    if value
        .chars()
        .any(|c| c.is_control() || matches!(c, '‘' | '’' | '‚' | '‛'))
    {
        return "'<请填写实际路径>'".into();
    }
    if powershell {
        format!("'{}'", value.replace('\'', "''"))
    } else {
        format!("'{}'", value.replace('\'', "'\\''"))
    }
}

pub fn invocation() -> String {
    if cfg!(windows) {
        powershell_command()
    } else {
        quote(&executable())
    }
}

pub enum Mode {
    Command,
    Json,
    Stdin,
}

/// Help and parse errors occur before a command has a reporter. Do not put long
/// examples, absolute paths or terminal instructions in captured output by default.
pub fn show_guide<'a>(args: impl IntoIterator<Item = &'a str>) -> bool {
    let mut force = false;
    for arg in args {
        match arg {
            "--" => break,
            "--quiet" | "--json" => return false,
            "--progress" => force = true,
            _ => {}
        }
    }
    force || (io::stdout().is_terminal() && io::stderr().is_terminal())
}

#[derive(Default)]
pub struct Progress(Option<Reporter>);

struct Reporter {
    command: &'static str,
    started: Instant,
    interactive: bool,
    phase: mpsc::SyncSender<Option<&'static str>>,
    timer: Option<std::thread::JoinHandle<()>>,
}

impl Progress {
    pub fn new(command: &'static str, mode: Mode, setting: Option<bool>) -> Self {
        let enabled = setting.unwrap_or_else(|| {
            io::stderr().is_terminal()
                && match mode {
                    Mode::Command => io::stdout().is_terminal(),
                    Mode::Json => false,
                    Mode::Stdin => io::stdin().is_terminal(),
                }
        });
        if !enabled {
            return Self::default();
        }
        // Bound pending updates during long streams. A timer is optional: failure
        // to start it must not abort a command or prevent an edit from completing.
        let (phase, rx) = mpsc::sync_channel(1);
        let timer = std::thread::Builder::new()
            .spawn(move || heartbeat(command, rx))
            .ok();
        Self(Some(Reporter {
            command,
            started: Instant::now(),
            interactive: io::stdin().is_terminal()
                && io::stdout().is_terminal()
                && io::stderr().is_terminal(),
            phase,
            timer,
        }))
    }

    pub fn enabled(&self) -> bool {
        self.0.is_some()
    }

    /// Console shortcuts must never reinterpret a piped client request, even with --progress.
    pub fn interactive(&self) -> bool {
        self.0.as_ref().is_some_and(|reporter| reporter.interactive)
    }

    pub fn note(&self, message: impl Display) {
        if let Some(reporter) = &self.0 {
            let _ = writeln!(io::stderr().lock(), "[{}] {message}", reporter.command);
        }
    }

    pub fn phase(&self, label: &'static str) {
        self.note(format_args!("{label}…"));
        self.track(label);
    }

    /// Per-request work only needs a message if it is slow, not two lines per frame.
    pub fn track(&self, label: &'static str) {
        if let Some(reporter) = &self.0 {
            let _ = reporter.phase.send(Some(label));
        }
    }

    pub fn waiting(&self, message: impl Display) {
        if let Some(reporter) = &self.0 {
            let _ = reporter.phase.send(None);
            self.note(message);
        }
    }

    pub fn finish(&mut self, result: impl Display) {
        if let Some(reporter) = self.0.take() {
            drop(reporter.phase);
            if let Some(timer) = reporter.timer {
                let _ = timer.join();
            }
            let _ = writeln!(
                io::stderr().lock(),
                "[{}] {result} · 总耗时 {} ms",
                reporter.command,
                reporter.started.elapsed().as_millis()
            );
        }
    }
}

// No polling while waiting for stdin. Report elapsed time, never a guessed percentage.
fn heartbeat(command: &str, rx: mpsc::Receiver<Option<&'static str>>) {
    let mut phase: Option<(&str, Instant)> = None;
    loop {
        let next = match phase {
            None => rx.recv().map_err(|_| mpsc::RecvTimeoutError::Disconnected),
            Some(_) => rx.recv_timeout(Duration::from_secs(10)),
        };
        match next {
            Ok(label) => phase = label.map(|label| (label, Instant::now())),
            Err(mpsc::RecvTimeoutError::Disconnected) => return,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if let Some((label, start)) = phase {
                    let _ = writeln!(
                        io::stderr().lock(),
                        "[{command}] {label}… 已用 {} 秒",
                        start.elapsed().as_secs()
                    );
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn path_suggestions_are_quoted_as_one_literal() {
        assert_eq!(shell_quote("a b's $name", true), "'a b''s $name'");
        assert_eq!(shell_quote("a b's $name", false), "'a b'\\''s $name'");
        for path in ["line\nbreak", "a’b", "\x1b[32m"] {
            assert!(!quote(path).contains(path));
        }
    }
}

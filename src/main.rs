// SPDX-License-Identifier: GPL-3.0-only
//! AradForge desktop, CLI and Stdio MCP entry point.

mod cli;
#[cfg(feature = "gui")]
mod desktop;

use std::process::ExitCode;

use arad_forge::service::diagnostics::Diagnostics;

#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

fn main() -> ExitCode {
    let args = std::env::args_os().skip(1).collect::<Vec<_>>();
    #[cfg(feature = "gui")]
    if args.is_empty() {
        return if desktop::run().is_ok() {
            ExitCode::SUCCESS
        } else {
            ExitCode::FAILURE
        };
    }
    let Some(args) = args
        .iter()
        .map(|arg| arg.to_str())
        .collect::<Option<Vec<_>>>()
    else {
        eprintln!("错误: 命令行参数不是有效的 Unicode 文本");
        return ExitCode::FAILURE;
    };

    let result = match args.as_slice() {
        ["mcp", rest @ ..] | ["cli", "mcp", rest @ ..] => run_mcp(rest),
        ["help", "mcp"] | ["cli", "help", "mcp"] => run_mcp(&["--help"]),
        ["cli", rest @ ..] => cli::run(rest),
        _ => cli::run(&args),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("错误: {err}");
            ExitCode::FAILURE
        }
    }
}

fn run_mcp(args: &[&str]) -> Result<(), String> {
    let diagnostics = Diagnostics::production();
    diagnostics.install_panic_hook();
    diagnostics.started("mcp_stdio");
    let args = args.iter().map(|arg| (*arg).to_owned()).collect::<Vec<_>>();
    let result = arad_forge::service::mcp::run_stdio_cli_with_diagnostics(&args, &diagnostics);
    diagnostics.finished(result.is_ok());
    result
}

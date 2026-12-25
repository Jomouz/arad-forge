// SPDX-License-Identifier: GPL-3.0-only
//! AradForge library facade:
//! - `core`: headless multi-format PVF / NKPI / JP2006 / Protected / NPK engine, text/encoding,
//!   PVF script core, and tag bookmark catalog (no GUI dependency)
//! - `service`: shared application session (`WorkspaceSession`), job runner (`JobRunner`) and MCP tools
//! - `ui` (feature `gui`): CPUI desktop workbench (`theme`, `keymap`, `widgets`, `views`, `shell`)

// Run library benchmarks with the desktop/CLI allocator. The Windows system
// heap can otherwise dominate parallel archive searches and trigger timeouts.
#[cfg(test)]
#[global_allocator]
static TEST_ALLOCATOR: mimalloc::MiMalloc = mimalloc::MiMalloc;

pub mod core;
pub mod service;

#[cfg(feature = "gui")]
pub mod ui;

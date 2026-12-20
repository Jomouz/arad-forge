// SPDX-License-Identifier: GPL-3.0-only
fn main() {
    println!("cargo:rerun-if-changed=assets/icons/arad-forge.rc");
    println!("cargo:rerun-if-changed=assets/icons/arad-forge.ico");

    embed_git_revision();
    #[cfg(feature = "gui")]
    embed_about_profile();

    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        embed_resource::compile_for(
            "assets/icons/arad-forge.rc",
            ["arad-forge"],
            embed_resource::NONE,
        )
        .manifest_required()
        .expect("failed to embed the AradForge executable icon");
    }
}

#[cfg(feature = "gui")]
fn embed_about_profile() {
    use std::{env, fs, path::PathBuf};

    const AVATAR: &str = "assets/about-avatar.png";
    println!("cargo:rerun-if-changed={AVATAR}");
    let out_dir = PathBuf::from(env::var_os("OUT_DIR").expect("missing Cargo output directory"));
    fs::write(out_dir.join("about-author.txt"), "AradForge\n")
        .expect("failed to embed the public project name");
    fs::copy(AVATAR, out_dir.join("about-avatar.png")).expect("failed to embed the public avatar");
}

fn embed_git_revision() {
    use std::path::Path;

    let dot_git = Path::new(".git");
    if !dot_git.exists() {
        return;
    }
    if dot_git.is_file() {
        println!("cargo:rerun-if-changed=.git");
    }

    let reference = git_output(&["symbolic-ref", "--quiet", "HEAD"]);
    watch_git_refs(reference.as_deref());

    let Some(revision) = git_output(&["rev-parse", "--short=12", "HEAD"]) else {
        return;
    };
    if !revision.bytes().all(|byte| byte.is_ascii_hexdigit()) || revision.len() < 12 {
        return;
    }
    println!("cargo:rustc-env=ARAD_FORGE_GIT_REVISION={revision}");
}

fn watch_git_refs(reference: Option<&str>) {
    use std::path::Path;

    let mut args = vec![
        "rev-parse",
        "--git-common-dir",
        "--git-path",
        "HEAD",
        "--git-path",
        "reftable/tables.list",
    ];
    if let Some(reference) = reference {
        args.extend(["--git-path", reference]);
    }
    let Some(output) = git_output(&args) else {
        return;
    };
    let mut paths = output.lines().map(Path::new);
    let (Some(common), Some(head), Some(worktree_table)) =
        (paths.next(), paths.next(), paths.next())
    else {
        return;
    };

    let shared_table = common.join("reftable/tables.list");
    let packed_refs = common.join("packed-refs");
    for path in [
        head,
        packed_refs.as_path(),
        shared_table.as_path(),
        worktree_table,
    ] {
        if path.is_file() {
            println!("cargo:rerun-if-changed={}", path.display());
        }
    }
    // A commit can create a loose branch ref over an existing packed ref.
    if !shared_table.is_file()
        && let Some(reference) = paths.next()
        && let Some(path) = reference.ancestors().find(|path| path.exists())
    {
        println!("cargo:rerun-if-changed={}", path.display());
    }
}

fn git_output(args: &[&str]) -> Option<String> {
    let output = std::process::Command::new("git")
        .arg("--git-dir=.git")
        .env_remove("GIT_COMMON_DIR")
        .args(args)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    Some(std::str::from_utf8(&output.stdout).ok()?.trim().to_owned())
}

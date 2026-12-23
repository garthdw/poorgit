//! Turns on the hooks in `.githooks`, as Cargo runs nothing after a clone. Someone who has set
//! `core.hooksPath` themselves, here or for every repository, keeps their setting.

use std::env;
use std::io;
use std::path::Path;
use std::process::{Command, Output};

fn main() -> io::Result<()> {
    println!("cargo::rerun-if-changed=build.rs");
    println!("cargo::rerun-if-env-changed=CI");
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    if env::var_os("CI").is_some() || !root.join(".git").exists() {
        return Ok(());
    }
    if git(&root, &["config", "--get", "core.hooksPath"])?
        .status
        .success()
    {
        return Ok(());
    }
    // Relative, so that each worktree runs the hooks of the branch it has checked out.
    let set = git(&root, &["config", "core.hooksPath", ".githooks"])?;
    if !set.status.success() {
        let error = String::from_utf8_lossy(&set.stderr);
        println!(
            "cargo::warning=can't turn on the git hooks: {}",
            error.trim()
        );
    }
    Ok(())
}

fn git(root: &Path, arguments: &[&str]) -> io::Result<Output> {
    Command::new("git")
        .arg("-C")
        .arg(root)
        .args(arguments)
        // Set when a git hook runs Cargo, perhaps for another repository.
        .env_remove("GIT_DIR")
        .output()
}

use std::process::Command;

fn main() {
    println!("cargo::rerun-if-env-changed=POORGIT_VERSION");
    // Each commit, checkout and reset adds to it, whichever branch it is on.
    if let Some(log) = git(&[
        "rev-parse",
        "--path-format=absolute",
        "--git-path",
        "logs/HEAD",
    ]) {
        println!("cargo::rerun-if-changed={log}");
    }
    // The release workflow sets it from the tag, so releases needn't bump `Cargo.toml`, whose
    // version says nothing about any other build.
    let version = std::env::var("POORGIT_VERSION").unwrap_or_else(|_| {
        git(&["rev-parse", "--short", "HEAD"])
            .map_or_else(|| "dev".to_owned(), |commit| format!("dev-{commit}"))
    });
    println!("cargo::rustc-env=POORGIT_VERSION={version}");
}

/// What `git` prints when run with `args`, or none outside a repository or without git.
fn git(args: &[&str]) -> Option<String> {
    let output = Command::new("git").args(args).output().ok()?;
    let printed = String::from_utf8(output.stdout).ok()?;
    output.status.success().then(|| printed.trim().to_owned())
}

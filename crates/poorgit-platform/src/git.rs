//! Finding git, and how it behaves on this system.

use std::ffi::OsString;
use std::path::Path;

/// Whether git has `core.precomposeUnicode`, which composes the accents of the names it finds on
/// disk.
pub const CAN_COMPOSE_ACCENTS: bool = cfg!(target_os = "macos");

/// The git to run where none is configured: the one on `PATH`, or `in_place_of` it.
pub fn find() -> OsString {
    let prefixes = ["/opt/homebrew", "/usr/local"];
    in_place_of(crate::on_path("git").as_deref(), prefixes.map(Path::new))
        .unwrap_or_else(|| "git".into())
}

/// The git to run in place of the one at `on_path` where that is macOS's `/usr/bin/git`, which
/// takes longer to find the real git than most commands take to run: Homebrew's, under one of
/// `prefixes`, or the real one.
fn in_place_of<'a>(
    on_path: Option<&Path>,
    prefixes: impl IntoIterator<Item = &'a Path>,
) -> Option<OsString> {
    if !cfg!(target_os = "macos") || on_path != Some(Path::new("/usr/bin/git")) {
        return None;
    }
    let homebrew = prefixes
        .into_iter()
        .map(|prefix| prefix.join("opt/git/bin/git"))
        .find(|git| git.is_file());
    homebrew.map(Into::into).or_else(git_behind_shim)
}

fn git_behind_shim() -> Option<OsString> {
    let found = crate::command("xcrun")
        .args(["--find", "git"])
        .output()
        .ok()?;
    let git = std::str::from_utf8(&found.stdout).ok()?.trim_end();
    (found.status.success() && Path::new(git).is_file()).then(|| git.into())
}

#[cfg(test)]
mod tests {
    use std::process::Command;

    use super::*;
    use anyhow::{Context as _, Result};
    use pretty_assertions::assert_eq;

    #[test]
    fn runs_a_git_on_path_that_isnt_macos_shim() -> Result<()> {
        let homebrew = tempfile::tempdir()?;
        let git = homebrew.path().join("opt/git/bin/git");
        std::fs::create_dir_all(git.parent().context("no directory")?)?;
        std::fs::write(&git, "")?;
        for on_path in [Some(Path::new("/nix/bin/git")), None] {
            assert_eq!(in_place_of(on_path, [homebrew.path()]), None);
        }
        Ok(())
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn runs_homebrews_git_or_the_real_one_in_place_of_macos_shim() -> Result<()> {
        use pretty_assertions::assert_ne;

        let shim = Some(Path::new("/usr/bin/git"));
        let homebrew = tempfile::tempdir()?;
        let real = in_place_of(shim, [homebrew.path()]).context("no git")?;
        assert_ne!(real, "/usr/bin/git");
        assert!(Command::new(&real).arg("version").status()?.success());

        let git = homebrew.path().join("opt/git/bin/git");
        std::fs::create_dir_all(git.parent().context("no directory")?)?;
        std::fs::write(&git, "")?;
        let found = in_place_of(shim, [Path::new("/nowhere"), homebrew.path()]);
        assert_eq!(found, Some(git.into()));
        Ok(())
    }
}

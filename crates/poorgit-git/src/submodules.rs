//! The repository's submodules, as lazygit's panel for them lists and changes them.

use std::path::{Component, Path, PathBuf};

use anyhow::{Context as _, Result, bail};
use gix::bstr::{BStr, BString, ByteSlice};

use crate::paths::exists;
use crate::repo::repository_in;
use crate::{DiscardLoss, GitCommand, Repo, loses_more};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Submodule {
    pub name: String,
    /// Where it is checked out, in the working tree.
    pub path: PathBuf,
    /// Where it is cloned from, as `.gitmodules` has it, or empty if it doesn't say.
    pub url: String,
    /// Whether there is a repository at `path`, rather than an empty directory or none.
    pub checked_out: bool,
}

/// The submodules, and changing them.
#[derive(Clone, Copy)]
pub struct RepoSubmodules<'repo> {
    repo: &'repo Repo,
}

impl Repo {
    /// The submodules.
    pub fn submodules(&self) -> RepoSubmodules<'_> {
        RepoSubmodules { repo: self }
    }
}

impl RepoSubmodules<'_> {
    /// The submodules `.gitmodules` names, by where they are in the working tree.
    pub fn list(&self) -> Result<Vec<Submodule>> {
        // With the file in neither the working tree nor the index, gix looks for it in `HEAD`,
        // which it can't read from a reftable.
        if self.repo.uses_reftable()
            && self.repo.gix.open_modules_file()?.is_none()
            && self
                .repo
                .gix
                .index_or_empty()?
                .entry_by_path(b".gitmodules".as_bstr())
                .is_none()
        {
            return Ok(Vec::new());
        }
        let Some(submodules) = self.repo.gix.submodules()? else {
            return Ok(Vec::new());
        };
        // gix gives the URLs of git's config in their place, which has relative ones made absolute.
        let modules = self.repo.workdir.join(".gitmodules");
        let modules = modules
            .exists()
            .then(|| gix::config::File::from_path_no_includes(modules, gix::config::Source::Local))
            .transpose()?;
        let url = |name: &BStr| {
            let url = (modules.as_ref()?).string_by("submodule", Some(name), "url")?;
            Some(url.to_str_lossy().into_owned())
        };
        submodules
            .map(|submodule| {
                let path = submodule.path()?;
                let path = gix::path::from_bstr(path.as_bstr())
                    .context("a submodule's path isn't a path here")?;
                let path = self.repo.workdir.join(path);
                Ok(Submodule {
                    name: submodule.name().to_str_lossy().into_owned(),
                    url: url(submodule.name()).unwrap_or_default(),
                    checked_out: path.join(".git").exists(),
                    path,
                })
            })
            .collect()
    }

    /// Clones `url` to `path` as submodule `name`, and stages it, as lazygit's `Add`.
    pub fn add_command(&self, name: &str, path: &str, url: &str) -> GitCommand {
        self.repo.writing([
            "submodule",
            "add",
            "--force",
            "--name",
            name,
            "--",
            url,
            path,
        ])
    }

    /// Has git's config know where submodule `name`, or each of them, is cloned from.
    pub fn init(&self, name: Option<&str>) -> Result<()> {
        let init = self.repo.writing(["submodule", "init", "--"]);
        match name {
            Some(name) => self.on(init, name)?.stdout()?,
            None => init.stdout()?,
        };
        Ok(())
    }

    /// Checks out the commit that the index has of submodule `name`, cloning it if need be.
    pub fn update_command(&self, name: &str) -> Result<GitCommand> {
        self.on(
            self.repo.writing(["submodule", "update", "--init", "--"]),
            name,
        )
    }

    /// As `update_submodule_command` of each submodule that is initialised, or `recursively` of
    /// all, those inside others too.
    pub fn update_all_command(&self, recursively: bool) -> GitCommand {
        let update = ["submodule", "update", "--init", "--recursive"];
        self.repo.writing(if recursively {
            &update[..]
        } else {
            &update[..2]
        })
    }

    /// Has submodule `name` cloned and fetched from `url`.
    pub fn set_url(&self, name: &str, url: &str) -> Result<()> {
        let key = format!("submodule.{name}.url");
        self.repo
            .run_git(&["config", "--file", ".gitmodules", &key, url])?;
        self.on(self.repo.writing(["submodule", "sync", "--"]), name)?
            .stdout()?;
        Ok(())
    }

    /// What `remove_submodule` would lose for good.
    pub fn losses(&self, name: &str) -> Result<Vec<DiscardLoss>> {
        let path = self.find(name)?.path;
        let mut losses = Vec::new();
        if self.git_dir(name)?.exists() {
            losses.push(DiscardLoss::History(self.repo.shown_path(&path)));
        }
        if path.exists() {
            self.repo.discard().find_losses(&path, &mut losses)?;
        }
        Ok(losses)
    }

    /// Deletes submodule `name` with its history, and stages that, losing no more than is
    /// `accepted`.
    pub fn remove(&self, name: &str, accepted: &[DiscardLoss]) -> Result<()> {
        if loses_more(&self.losses(name)?, accepted) {
            bail!("{name} has changed since it was checked");
        }
        let path = self.path(name)?;
        let section = format!("submodule.{name}");
        let git_dir = self.git_dir(name)?;
        // First, as git refuses while `.gitmodules` has changes that aren't staged.
        if self.repo.working_tree().is_submodule(path.as_bstr())? {
            self.repo.git_on_paths(
                self.repo.writing(["rm", "--force", "--quiet", "--"]),
                &[path],
            )?;
        } else {
            let unchanged = ["diff", "--quiet", "--", ".gitmodules"];
            if self.repo.reading(unchanged).stdout().is_err() {
                bail!("Stage or discard your changes to .gitmodules first");
            }
            let checkout = self.find(name)?.path;
            // `.gitmodules` can name any directory.
            if let Ok([found, _]) = repository_in(&self.repo.git, &checkout)
                && git_dir.exists()
                && found.canonicalize()? == git_dir.canonicalize()?
            {
                std::fs::remove_dir_all(&checkout)
                    .with_context(|| format!("couldn't delete {}", checkout.display()))?;
            }
            self.repo.run_git(&[
                "config",
                "--file",
                ".gitmodules",
                "--remove-section",
                &section,
            ])?;
            // Not one that git doesn't track.
            self.repo
                .run_git(&["add", "--update", "--", ".gitmodules"])?;
        }
        let config = self
            .repo
            .reading(["config", "--local", "--name-only", "--list"])
            .stdout()?;
        let prefix = format!("{section}.");
        if config.lines().any(|key| key.starts_with(prefix.as_bytes())) {
            self.repo
                .run_git(&["config", "--local", "--remove-section", &section])?;
        }
        if git_dir.exists() {
            std::fs::remove_dir_all(&git_dir)
                .with_context(|| format!("couldn't delete {}", git_dir.display()))?;
        }
        Ok(())
    }

    /// What `deinit_submodules` would lose for good.
    pub fn deinit_losses(&self) -> Result<Vec<DiscardLoss>> {
        let mut losses = Vec::new();
        for submodule in self.list()? {
            if submodule.checked_out {
                self.repo
                    .discard()
                    .find_worktree_losses(&submodule.path, &mut losses)?;
            }
        }
        Ok(losses)
    }

    /// Empties the directory of each submodule, keeping its history, and has git's config forget
    /// it, losing no more than is `accepted`.
    pub fn deinit(&self, accepted: &[DiscardLoss]) -> Result<()> {
        if loses_more(&self.deinit_losses()?, accepted) {
            bail!("a submodule has changed since they were checked");
        }
        self.repo
            .run_git(&["submodule", "deinit", "--all", "--force"])
    }

    fn find(&self, name: &str) -> Result<Submodule> {
        (self.list()?.into_iter())
            .find(|submodule| submodule.name == name)
            .with_context(|| format!("there is no submodule {name} any more"))
    }

    /// Where submodule `name` is, from the root of the working tree.
    fn path(&self, name: &str) -> Result<BString> {
        let path = self.find(name)?.path;
        let path = gix::path::into_bstr(path.strip_prefix(&self.repo.workdir)?.to_owned())?;
        Ok(gix::path::to_unix_separators_on_windows(path).into_owned())
    }

    /// `command`, whose last argument is `--`, on submodule `name` alone.
    fn on(&self, mut command: GitCommand, name: &str) -> Result<GitCommand> {
        let path = self.path(name)?;
        command
            .args
            .push(gix::path::from_bstr(path.as_bstr())?.as_os_str().to_owned());
        Ok(command.with_env(&[("GIT_LITERAL_PATHSPECS", "1")]))
    }

    /// Where git keeps the history of submodule `name`, for this worktree. Whoever wrote
    /// `.gitmodules` chose the name, which mustn't lead elsewhere.
    fn git_dir(&self, name: &str) -> Result<PathBuf> {
        let is_inside = |part| matches!(part, Component::Normal(_));
        if name.is_empty() || !Path::new(name).components().all(is_inside) {
            bail!("'{name}' isn't a name git gives a submodule");
        }
        Ok(self.repo.gix.git_dir().join("modules").join(name))
    }

    /// Stashes the uncommitted changes in submodule `path`, untracked ones too, and checks out
    /// the commit the repository has for it, as lazygit's `ResetSubmodule`, taking out of the
    /// index a change of the commit staged for it. A new submodule only has the staged one.
    pub fn reset(&self, path: &BStr) -> Result<()> {
        let submodule = self.repo.full_path(path)?;
        // One not checked out has no changes to keep, and git there would stash this repository's.
        let git_dir = submodule.join(".git");
        if exists(&git_dir) && self.repo.file_above(&git_dir).is_none() {
            self.repo
                .git
                .writing(&submodule, ["stash", "--include-untracked"])
                .run()?;
        }
        if !self.repo.modes_in_head(&[path])?.is_empty() {
            self.repo
                .git_on_paths(self.repo.writing(["reset", "--"]), &[path])?;
        }
        self.repo.git_on_paths(
            self.repo
                .writing(["submodule", "update", "--init", "--force", "--"]),
            &[path],
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;
    use crate::test_support::{git, isolate, open_repo, repo_with_commits};

    /// A repository with submodule `lib`, checked out at `deps/lib`, and the one it is cloned from.
    fn repo_with_a_submodule() -> Result<(tempfile::TempDir, tempfile::TempDir, Repo)> {
        isolate();
        let upstream = repo_with_commits(2)?;
        let dir = repo_with_commits(1)?;
        let url = upstream.path().to_string_lossy().into_owned();
        let repo = open_repo(dir.path())?;
        repo.submodules()
            .add_command("lib", "deps/lib", &url)
            .run_with_credentials(|_| None)?;
        git(dir.path(), &["commit", "-q", "-m", "lib"])?;
        Ok((dir, upstream, repo))
    }

    fn status(dir: &tempfile::TempDir) -> Result<String> {
        git(dir.path(), &["status", "--porcelain"])
    }

    fn submodule_config(dir: &tempfile::TempDir) -> Result<String> {
        let config = git(dir.path(), &["config", "--local", "--name-only", "--list"])?;
        let keys = config.lines().filter(|key| key.starts_with("submodule."));
        Ok(keys.collect::<Vec<_>>().join(" "))
    }

    #[test]
    fn adds_and_removes_a_submodule() -> Result<()> {
        let (dir, upstream, repo) = repo_with_a_submodule()?;
        assert_eq!(
            repo.submodules().list()?,
            [Submodule {
                name: "lib".into(),
                path: repo.workdir().join("deps/lib"),
                url: upstream.path().to_string_lossy().into_owned(),
                checked_out: true,
            }]
        );

        let history = DiscardLoss::History("deps/lib".into());
        assert_eq!(
            repo.submodules().losses("lib")?,
            std::slice::from_ref(&history)
        );
        std::fs::write(dir.path().join("deps/lib/new"), "new\n")?;
        let losses = [history.clone(), DiscardLoss::Changes("deps/lib".into())];
        assert_eq!(repo.submodules().losses("lib")?, losses);
        assert!(repo.submodules().remove("lib", &[history]).is_err());
        assert!(dir.path().join("deps/lib/new").exists());

        repo.submodules().remove("lib", &losses)?;
        assert_eq!(status(&dir)?, "M  .gitmodules\nD  deps/lib\n");
        assert_eq!(submodule_config(&dir)?, "");
        assert!(!dir.path().join(".git/modules/lib").exists());
        assert_eq!(repo.submodules().list()?, []);
        Ok(())
    }

    #[test]
    fn removes_nothing_while_gitmodules_has_changes_not_staged() -> Result<()> {
        let (dir, _upstream, repo) = repo_with_a_submodule()?;
        repo.submodules().set_url("lib", "../elsewhere")?;
        // Opened again for git's config as it is now, with the URL made absolute.
        let repo = open_repo(dir.path())?;
        assert_eq!(repo.submodules().list()?[0].url, "../elsewhere");
        let losses = repo.submodules().losses("lib")?;
        assert!(repo.submodules().remove("lib", &losses).is_err());
        assert_eq!(repo.submodules().losses("lib")?, losses);
        assert_eq!(status(&dir)?, " M .gitmodules\n");
        Ok(())
    }

    #[test]
    fn removes_a_submodule_that_the_index_does_not_have() -> Result<()> {
        let (dir, _upstream, repo) = repo_with_a_submodule()?;
        git(dir.path(), &["rm", "-q", "--cached", "deps/lib"])?;
        let losses = repo.submodules().losses("lib")?;
        repo.submodules().remove("lib", &losses)?;
        assert_eq!(status(&dir)?, "M  .gitmodules\nD  deps/lib\n");
        assert!(!dir.path().join("deps/lib").exists());
        assert!(!dir.path().join(".git/modules/lib").exists());
        Ok(())
    }

    #[test]
    fn keeps_a_directory_that_is_not_the_submodules_it_removes() -> Result<()> {
        let (dir, _upstream, repo) = repo_with_a_submodule()?;
        std::fs::create_dir(dir.path().join("mine"))?;
        std::fs::write(dir.path().join("mine/file"), "mine\n")?;
        let path = ["config", "--file", ".gitmodules", "submodule.lib.path"];
        git(dir.path(), &[&path[..], &["mine"]].concat())?;
        let losses = repo.submodules().losses("lib")?;
        assert!(repo.submodules().remove("lib", &losses).is_err());
        assert!(dir.path().join(".git/modules/lib").exists());

        git(dir.path(), &["add", ".gitmodules"])?;
        repo.submodules().remove("lib", &losses)?;
        assert!(dir.path().join("mine/file").exists());
        Ok(())
    }

    #[test]
    fn checks_out_and_empties_submodules() -> Result<()> {
        let (dir, _upstream, repo) = repo_with_a_submodule()?;
        let file = dir.path().join("deps/lib/.git");
        assert_eq!(repo.submodules().deinit_losses()?, []);
        repo.submodules().deinit(&[])?;
        assert!(!file.exists());
        assert_eq!(submodule_config(&dir)?, "");

        repo.submodules()
            .update_all_command(false)
            .run_with_credentials(|_| None)?;
        assert!(!file.exists(), "it isn't initialised");
        repo.submodules().init(None)?;
        assert_eq!(
            submodule_config(&dir)?,
            "submodule.lib.active submodule.lib.url"
        );
        repo.submodules()
            .update_all_command(false)
            .run_with_credentials(|_| None)?;
        assert!(file.exists());

        repo.submodules().deinit(&[])?;
        repo.submodules()
            .update_command("lib")?
            .run_with_credentials(|_| None)?;
        assert!(file.exists());

        std::fs::write(dir.path().join("deps/lib/new"), "new\n")?;
        let losses = repo.submodules().deinit_losses()?;
        assert_eq!(losses, [DiscardLoss::Changes("deps/lib".into())]);
        assert!(repo.submodules().deinit(&[]).is_err());
        repo.submodules().deinit(&losses)?;
        assert!(!file.exists());
        Ok(())
    }

    #[test]
    fn deletes_no_directory_that_a_submodules_name_leads_to() -> Result<()> {
        let (dir, _upstream, repo) = repo_with_a_submodule()?;
        for name in ["", "..", "../objects", "/tmp", "lib/../../refs"] {
            assert!(repo.submodules().git_dir(name).is_err(), "{name}");
        }
        assert!(
            repo.submodules()
                .git_dir("deps/lib")?
                .starts_with(repo.gix.git_dir())
        );
        drop(dir);
        Ok(())
    }
}

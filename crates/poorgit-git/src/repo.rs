use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use anyhow::{Context as _, Result, bail, ensure};
use gix::bstr::ByteSlice;

use crate::command_log::CommandLog;
use crate::history::DecodedCommits;
use crate::{Commands, GitCommand, GitProgram};
use gix::ObjectId;

#[derive(Clone)]
pub struct Repo {
    pub(crate) git: GitProgram,
    pub(crate) gix: gix::Repository,
    pub(crate) workdir: PathBuf,
    pub(crate) decoded_commits: Arc<Mutex<DecodedCommits>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Head {
    /// The checked-out branch's short name, even before its first commit.
    Branch(String),
    /// The abbreviated id of the commit `HEAD` points at.
    Detached(String),
}

impl Repo {
    /// Opens the repository at `path`, to run `git` in.
    pub fn open(path: &Path, git: &GitProgram) -> Result<Self> {
        let gix = discover(path)
            .with_context(|| format!("{} is not in a git repository", path.display()))?;
        let Some(workdir) = gix.workdir() else {
            bail!(
                "{} is a bare repository, which has no files to show",
                gix.git_dir().display()
            );
        };
        // gix gives the worktree relative to `path`, which names nothing when `path` is `.`.
        let workdir = workdir
            .canonicalize()
            .with_context(|| format!("couldn't resolve {}", workdir.display()))?;
        Ok(Self {
            git: git.clone(),
            gix,
            workdir,
            decoded_commits: Arc::default(),
        })
    }

    pub fn workdir(&self) -> &Path {
        &self.workdir
    }

    /// The git it runs.
    pub fn git(&self) -> &GitProgram {
        &self.git
    }

    /// Has the commands it runs from now on logged to `log`.
    pub fn logging_to(self, log: CommandLog) -> Self {
        Self {
            git: self.git.logging_to(log),
            ..self
        }
    }

    /// Opens the repository again, for the config git has changed since, such as the upstream
    /// a push set: gix reads the config once, as it opens a repository. Keeps the commits decoded.
    pub fn reopen(&mut self) -> Result<()> {
        *self = Self {
            decoded_commits: self.decoded_commits.clone(),
            ..Self::open(&self.workdir, &self.git)?
        };
        Ok(())
    }

    pub fn commands(&self) -> Commands {
        Commands {
            git: self.git.clone(),
            workdir: self.workdir.clone(),
            object_hash: self.gix.object_hash(),
            composes_accents: self.composes_accents(),
        }
    }

    /// Whether git signs commits, as `commit.gpgSign` says.
    pub fn signs_commits(&self) -> Result<bool> {
        self.config_flag("commit.gpgSign")
    }

    /// Whether git signs tags, as `tag.gpgSign` says.
    pub fn signs_tags(&self) -> Result<bool> {
        self.config_flag("tag.gpgSign")
    }

    /// Boolean setting `key`, false if it isn't set. Asked of git rather than gix, so that it is
    /// the answer of the git that commits.
    fn config_flag(&self, key: &str) -> Result<bool> {
        let output = self
            .reading(["config", "--type=bool", "--get", key])
            .output()?;
        // git config exits with 1 for a setting that isn't set.
        match output.status.code() {
            Some(0) => Ok(output.stdout.trim() == b"true"),
            Some(1) => Ok(false),
            _ => bail!(
                "git config --get {key} failed: {}",
                output.stderr.to_str_lossy().trim()
            ),
        }
    }

    /// Whether git runs a hook for `event`, from the hooks directory or the config, as `git
    /// hook list` finds them.
    pub fn has_hook(&self, event: &str) -> Result<bool> {
        let output = self.reading(["hook", "list", event]).output()?;
        match output.status.code() {
            Some(0) => Ok(true),
            // None found.
            Some(1) => Ok(false),
            // git before `hook list` runs only the hooks directory's, and those executable.
            _ => {
                let path = format!("hooks/{event}");
                let path = self.reading(["rev-parse", "--git-path", &path]).stdout()?;
                let path = self.workdir.join(path.trim().to_path()?);
                Ok(poorgit_platform::is_executable(&path))
            }
        }
    }

    pub fn head(&self) -> Result<Head> {
        self.worktree_head(&self.gix)
    }

    /// What is checked out in `worktree`, one of this repository's.
    pub(crate) fn worktree_head(&self, worktree: &gix::Repository) -> Result<Head> {
        if self.uses_reftable() {
            return self.cli_head(worktree.git_dir());
        }
        let head = worktree.head()?;
        Ok(match head.referent_name() {
            Some(name) => Head::Branch(name.shorten().to_string()),
            None => Head::Detached(
                head.id()
                    .map_or_else(String::new, |id| id.shorten_or_id().to_string()),
            ),
        })
    }

    /// Asks by git dir, as a worktree's own directory may be gone.
    fn cli_head(&self, git_dir: &Path) -> Result<Head> {
        let mut git_dir_arg = OsString::from("--git-dir=");
        git_dir_arg.push(git_dir.canonicalize()?);
        let git_dir_arg = git_dir_arg.as_os_str();
        let branch = self
            .reading([
                git_dir_arg,
                "symbolic-ref".as_ref(),
                "-q".as_ref(),
                "HEAD".as_ref(),
            ])
            .output()?;
        if branch.status.success() {
            let name = branch.stdout.trim();
            // `--short` would leave `heads/` before a name that a tag shares.
            let name = name.strip_prefix(b"refs/heads/").unwrap_or(name);
            return Ok(Head::Branch(name.to_str_lossy().into_owned()));
        }
        let id = self
            .reading([
                git_dir_arg,
                "rev-parse".as_ref(),
                "--short".as_ref(),
                "HEAD".as_ref(),
            ])
            .stdout()?;
        Ok(Head::Detached(id.to_str_lossy().trim().to_owned()))
    }

    /// Whether `HEAD` has a commit, as it doesn't on a branch before its first.
    pub fn has_commits(&self) -> Result<bool> {
        Ok(self.head_id()?.is_some())
    }

    /// The commit `HEAD` is at, or none before the first one.
    pub(crate) fn head_id(&self) -> Result<Option<gix::ObjectId>> {
        if self.uses_reftable() {
            return self.cli_root_ref("HEAD");
        }
        let id = self.gix.head()?.try_into_peeled_id()?;
        Ok(id.map(gix::Id::detach))
    }

    pub(crate) fn ref_id(&self, name: &str) -> Result<String> {
        if self.uses_reftable() {
            return self.reading(["rev-parse", "--verify", name]).line();
        }
        Ok(self.gix.find_reference(name)?.peel_to_id()?.to_string())
    }

    /// What `name`, a ref outside `refs/` such as `HEAD`, points at. Unlike `git rev-parse`,
    /// `git for-each-ref` tells a missing ref from a failure.
    pub(crate) fn cli_root_ref(&self, name: &str) -> Result<Option<gix::ObjectId>> {
        let output = self
            .reading([
                "for-each-ref",
                "--include-root-refs",
                "--format=%(objectname)",
                name,
            ])
            .stdout()?;
        let id = output.trim();
        (!id.is_empty())
            .then(|| gix::ObjectId::from_hex(id).with_context(|| format!("no id for {name}")))
            .transpose()
    }

    /// Whether `name` names a commit, as a branch, tag or hash does.
    pub fn resolves(&self, name: &str) -> bool {
        self.commit_named(name).is_ok()
    }

    /// The hash of the commit that `name` names, as a branch, tag, hash or the like of `HEAD~2`
    /// does.
    pub fn commit_named(&self, name: &str) -> Result<String> {
        let commit = format!("{name}^{{commit}}");
        self.reading([
            "rev-parse",
            "--verify",
            "--quiet",
            "--end-of-options",
            &commit,
        ])
        .line()
        .map_err(|_| anyhow::anyhow!("There is no commit called '{name}'"))
    }

    /// gix can't read reftable refs, so it can't find `HEAD`'s tree there.
    pub(crate) fn uses_reftable(&self) -> bool {
        self.gix
            .config_snapshot()
            .string("extensions.refStorage")
            .is_some_and(|storage| storage == "reftable")
    }

    /// A git command in the working tree that only reads.
    pub(crate) fn reading(
        &self,
        args: impl IntoIterator<Item = impl Into<OsString>>,
    ) -> GitCommand {
        self.git.reading(&self.workdir, args)
    }

    /// A git command in the working tree that changes something.
    pub(crate) fn writing(
        &self,
        args: impl IntoIterator<Item = impl Into<OsString>>,
    ) -> GitCommand {
        self.git.writing(&self.workdir, args)
    }

    /// Runs git in the working tree for what it changes rather than what it prints.
    pub(crate) fn run_git(&self, args: &[impl AsRef<OsStr>]) -> Result<()> {
        self.writing(args).stdout()?;
        Ok(())
    }

    /// The commit `HEAD` is at, in full.
    pub fn head_hash(&self) -> Result<String> {
        let id = self.head_id()?.context("there are no commits yet")?;
        Ok(id.to_string())
    }

    /// Fails if `HEAD` has moved from the commit `head`, if any, that something was planned on.
    pub fn check_head_is_still(&self, head: Option<&str>) -> Result<()> {
        if head.is_some() {
            let now = self.head_id()?.map(|id| id.to_string());
            ensure!(
                now.as_deref() == head,
                "HEAD has moved since you chose this, so nothing was done. Look at the commits \
                 again before you retry."
            );
        }
        Ok(())
    }

    /// The tree with no files, which a root commit's changes are from.
    pub fn empty_tree(&self) -> String {
        self.gix.object_hash().empty_tree().to_string()
    }

    /// The commit checked out, or the empty tree if there are no commits yet.
    pub fn head_or_empty_tree(&self) -> Result<String> {
        let head = self.head_id()?;
        Ok(head.map_or_else(|| self.empty_tree(), |id| id.to_string()))
    }

    /// The commit whose whole hash is `hash`.
    pub(crate) fn find_commit(&self, hash: &str) -> Result<gix::Commit<'_>> {
        Ok(self.gix.find_commit(ObjectId::from_hex(hash.as_bytes())?)?)
    }
}

pub(crate) fn discover(path: &Path) -> gix::Result<gix::Repository> {
    // These options leave out `GIT_INDEX_FILE` and the like, which name the repository that git
    // may have started poorgit for. The trust is still what gix found, as none is set.
    let options = |options: gix::open::Options, _| options.clone_without_trust();
    Ok(gix::ThreadSafeRepository::discover_opts(path, Default::default(), options)?.into())
}

/// The git dir of the repository checked out in `directory`, and the one it shares with its other
/// worktrees, as git finds them. Fails if git doesn't trust who owns it.
pub(crate) fn repository_in(git: &GitProgram, directory: &Path) -> Result<[PathBuf; 2]> {
    let args = [
        "rev-parse",
        "--path-format=absolute",
        "--git-dir",
        "--git-common-dir",
    ];
    let dirs = git.reading_repository(directory, args).stdout()?;
    let [found, common_dir] = dirs.lines().collect::<Vec<_>>()[..] else {
        bail!("git gave no git dir for {}", directory.display());
    };
    let found = gix::path::from_bstr(found.as_bstr())?.into_owned();
    // Where `.git` is a directory but no repository, git goes on to find the one around it.
    let git_dir = directory.join(".git");
    if !git_dir.is_file() && git_dir.canonicalize()? != found.canonicalize()? {
        bail!("{} is not a git repository", git_dir.display());
    }
    let common_dir = gix::path::from_bstr(common_dir.as_bstr())?.into_owned();
    Ok([found, common_dir])
}

/// `hash` abbreviated for a message, as lazygit's `ShortHash`.
pub fn short_hash(hash: &str) -> &str {
    hash.get(..8).unwrap_or(hash)
}

use std::fmt;

use anyhow::Result;
use gix::bstr::ByteSlice;

use crate::command::ENGLISH;
use crate::{DiscardLoss, GitCommand, Repo, Reset, ResetMode, loses_more, undo};

impl Repo {
    /// Checks out `to` with `reflog_action` naming why in the reflog, stashing the changes to
    /// tracked files around it.
    pub(crate) fn checkout_for(&self, to: &str, reflog_action: &str) -> Result<()> {
        self.stash().with_auto_stash(&undo::stash_message(to), || {
            self.writing(["checkout", "--no-overwrite-ignore", to, "--"])
                .with_env(&[("GIT_REFLOG_ACTION", reflog_action)])
                .stdout()?;
            Ok(())
        })
    }

    /// Checks out local branch `name`, or what else it names, unless that would lose more than is
    /// `accepted`, as the others here that check something out.
    pub fn checkout(&self, name: &str, accepted: &[DiscardLoss]) -> Result<()> {
        let branch = format!("refs/heads/{name}");
        let to = if self.resolves(&branch) {
            &branch
        } else {
            name
        };
        self.run_checkout(&[name, "--"], to, accepted)
    }

    /// Runs `git checkout` of `to`, with `args`, in English, to tell `WouldLose` and
    /// `ChangesInTheWay` apart. The line lazygit's `IsSwitchBranchUncommittedChangesError` looks
    /// for is advice, which `advice.commitBeforeMerge` turns off.
    pub(crate) fn run_checkout(
        &self,
        args: &[&str],
        to: &str,
        accepted: &[DiscardLoss],
    ) -> Result<()> {
        let overwrites =
            !accepted.is_empty() && !loses_more(&self.losses().checking_out(to)?, accepted);
        let ignored = if overwrites {
            "--overwrite-ignore"
        } else {
            "--no-overwrite-ignore"
        };
        let args = [&["checkout", ignored], args].concat();
        let Err(error) = self.writing(&args).with_env(&ENGLISH).stdout() else {
            return Ok(());
        };
        let said = format!("{error:#}");
        // git says everything that is in the way at once.
        if !overwrites
            && [
                "untracked working tree files would be overwritten by checkout",
                "would lose untracked files in them",
            ]
            .iter()
            .any(|reason| said.contains(reason))
        {
            let losses = self.losses().checking_out(to)?;
            if !losses.is_empty() {
                return Err(WouldLose(losses).into());
            }
        }
        if said
            .contains("Your local changes to the following files would be overwritten by checkout")
        {
            return Err(ChangesInTheWay(said).into());
        }
        Err(error)
    }

    /// Checks out what was checked out before, as lazygit's `CheckoutPreviousRef`: by its name
    /// if it was a local branch, so that `HEAD` is on it, else detached at it, as `-` does.
    pub fn checkout_previous(&self, accepted: &[DiscardLoss]) -> Result<()> {
        let previous = self
            .reading(["rev-parse", "--symbolic-full-name", "@{-1}"])
            .stdout();
        match previous
            .as_deref()
            .map(|name| name.trim().strip_prefix(b"refs/heads/"))
        {
            Ok(Some(branch)) => self.checkout(&branch.to_str_lossy(), accepted),
            _ => self.run_checkout(&["-", "--"], "@{-1}", accepted),
        }
    }

    /// Checks out remote-tracking branch `remote_branch`, such as `origin/main`, as a new local
    /// branch that tracks it.
    pub fn checkout_remote_branch(
        &self,
        remote_branch: &str,
        accepted: &[DiscardLoss],
    ) -> Result<()> {
        let reference = format!("refs/remotes/{remote_branch}");
        self.run_checkout(&["--track", &reference, "--"], &reference, accepted)
    }

    /// Creates branch `name` at `base`, or at `HEAD`, and checks it out, as lazygit's
    /// `NewBranch`.
    pub fn create_branch(
        &self,
        name: &str,
        base: Option<&str>,
        accepted: &[DiscardLoss],
    ) -> Result<()> {
        match base {
            Some(base) => self.run_checkout(&["-b", name, base, "--"], base, accepted),
            // Writes no files, which git looks for what is in the way of where told not to
            // overwrite any.
            None => self.run_git(&["checkout", "-b", name, "--"]),
        }
    }

    /// Checks out local branch `name`, discarding every change to tracked files and what else is in
    /// its way, unless that is more than is `accepted`, as lazygit's force checkout.
    pub fn force_checkout(&self, name: &str, accepted: &[DiscardLoss]) -> Result<()> {
        let plan = self.reset().plan(&Reset::To {
            to: format!("refs/heads/{name}"),
            mode: ResetMode::Hard,
            head: None,
        })?;
        if loses_more(plan.losses(), accepted) {
            return Err(WouldLose(plan.losses().to_vec()).into());
        }
        self.run_git(&["checkout", "--force", "--no-recurse-submodules", name, "--"])
    }

    pub fn rename_branch(&self, from: &str, to: &str) -> Result<()> {
        self.run_git(&["branch", "--move", from, to])
    }

    /// Deletes the local branches `names`, merged or not.
    pub fn delete_branches(&self, names: &[String]) -> Result<()> {
        let mut args = vec!["branch", "-D"];
        args.extend(names.iter().map(String::as_str));
        self.run_git(&args)
    }

    /// Tags `at`, or `HEAD`, as `name`: annotated with `message` unless it is blank, else
    /// lightweight, as lazygit's tag commands. A lightweight tag can't be signed, so
    /// `tag.gpgSign`, with which git would demand a message, is overridden for it.
    pub fn create_tag_command(&self, name: &str, at: Option<&str>, message: &str) -> GitCommand {
        let mut args = vec!["tag"];
        if message.trim().is_empty() {
            args.extend(["--no-sign", "--", name]);
            args.extend(at);
        } else {
            args.push(name);
            args.extend(at);
            args.extend(["-m", message]);
        }
        self.writing(args)
    }

    pub fn delete_tag(&self, name: &str) -> Result<()> {
        self.run_git(&["tag", "-d", name])
    }

    /// `git push` of tag `name` to `remote`.
    pub fn push_tag_command(&self, remote: &str, name: &str) -> GitCommand {
        self.writing(["push", remote, "tag", name])
    }

    /// The names of the tags at commit `hash`, a line each.
    pub fn tags_at(&self, hash: &str) -> Result<String> {
        self.reading(["tag", "--points-at", hash]).line()
    }
}

/// git refused a checkout as it would overwrite changes to tracked files, which stashing them
/// around it carries across.
#[derive(Debug)]
pub struct ChangesInTheWay(String);

impl fmt::Display for ChangesInTheWay {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ChangesInTheWay {}

/// git refused as it would lose these, which weren't accepted.
#[derive(Debug)]
pub struct WouldLose(pub Vec<DiscardLoss>);

impl fmt::Display for WouldLose {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "this would lose {:?}", self.0)
    }
}

impl std::error::Error for WouldLose {}

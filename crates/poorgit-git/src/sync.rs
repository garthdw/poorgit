//! Fetching, pulling and pushing, with git's and ssh's questions for credentials answered by
//! the user, as lazygit's `runAndDetectCredentialRequest` does.

use std::collections::BTreeSet;
use std::fmt;
use std::io::{Read as _, Write as _};
use std::path::PathBuf;
use std::sync::{LazyLock, Mutex, MutexGuard, PoisonError};

use anyhow::{Context as _, Result, bail, ensure};
use gix::ObjectId;
use gix::bstr::{BString, ByteSlice as _};
use poorgit_platform::pty::{self, CommandBuilder, ProcessGroup, Pty};
use regex::Regex;

use crate::command::{ENGLISH, check_output};
use crate::discard::nul_separated;
use crate::history::RefMap;
use crate::{Commands, DiscardLoss, GitCommand, Head, Refs, Repo, command_log, short_ref_name};

/// What git, or ssh under it, asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Credential {
    Username,
    Password,
    Passphrase,
    Pin,
    Token,
}

impl Credential {
    /// Whether what is typed for it is hidden.
    pub fn is_secret(self) -> bool {
        self != Credential::Username
    }
}

/// Stops a command that another thread runs with `GitCommand::run_stoppable`.
#[derive(Debug, Default)]
pub struct Stopper(Mutex<Stoppable>);

#[derive(Debug, Default)]
enum Stoppable {
    #[default]
    NotRunning,
    Running(ProcessGroup),
    Stopped,
}

impl Stopper {
    /// Stops the command, at once if it has yet to start. git removes its lock files as it goes.
    pub fn stop(&self) {
        let mut state = self.state();
        if let Stoppable::Running(group) = &*state {
            group.hang_up();
        }
        *state = Stoppable::Stopped;
    }

    pub fn is_stopped(&self) -> bool {
        matches!(*self.state(), Stoppable::Stopped)
    }

    /// Has `stop` stop `group`, until what this gives is dropped.
    fn started(&self, group: ProcessGroup) -> Running<'_> {
        let mut state = self.state();
        match *state {
            Stoppable::Stopped => group.hang_up(),
            _ => *state = Stoppable::Running(group),
        }
        Running(self)
    }

    fn state(&self) -> MutexGuard<'_, Stoppable> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

struct Running<'stopper>(&'stopper Stopper);

impl Drop for Running<'_> {
    fn drop(&mut self) {
        let mut state = self.0.state();
        if let Stoppable::Running(_) = *state {
            *state = Stoppable::NotRunning;
        }
    }
}

/// Where a branch with no upstream yet goes: a remote, and the branch's name there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewUpstream {
    pub remote: String,
    pub branch: String,
}

impl NewUpstream {
    /// Its short name, such as `origin/main`.
    pub fn name(&self) -> String {
        format!("{}/{}", self.remote, self.branch)
    }
}

/// How a pull brings together a branch and an upstream that have both moved on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reconcile {
    Merge,
    Rebase,
}

/// A pull that needs to be told how to `Reconcile`, as neither `pull.rebase` nor `pull.ff` says.
#[derive(Debug)]
pub struct Diverged;

impl fmt::Display for Diverged {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("the branch and its upstream have diverged")
    }
}

impl std::error::Error for Diverged {}

/// Where a push goes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PushTarget {
    /// The branch's upstream.
    Upstream,
    /// A branch of the same name, which becomes the upstream, as `push.default: current` has it.
    Current,
    /// A new upstream.
    New(NewUpstream),
}

/// The commit that a branch is at on its remote, which a forced push may replace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteTip {
    /// The branch, by its full name on its remote.
    pub of: NewUpstream,
    pub hash: String,
}

/// A `git push`, and what finds the commit in its way if it is rejected.
pub struct Push {
    command: GitCommand,
    find_tip: Option<(NewUpstream, GitCommand)>,
}

impl Push {
    /// Pushes, giving what a forced push would replace if it is rejected for being there and only
    /// the remote can say so. Fails if `stopper` stops it.
    pub fn run(
        &self,
        stopper: &Stopper,
        mut ask: impl FnMut(Credential) -> Option<String>,
    ) -> Result<Option<RemoteTip>> {
        let Err(rejected) = self.command.run_stoppable(stopper, &mut ask) else {
            return Ok(None);
        };
        let message = rejected.to_string();
        // Other reasons for a rejection stand whether or not it is forced.
        let diverged = ["(fetch first)", "(non-fast-forward)", "(stale info)"]
            .iter()
            .any(|reason| message.contains(reason));
        let Some((of, command)) = self.find_tip.as_ref().filter(|_| diverged) else {
            return Err(rejected);
        };
        let Ok(listed) = command.run_stoppable(stopper, &mut ask) else {
            return Err(rejected);
        };
        let tip = listed.lines().find_map(|line| {
            let (hash, name) = line.split_once('\t')?;
            (name == of.branch).then(|| RemoteTip {
                of: of.clone(),
                hash: hash.to_owned(),
            })
        });
        tip.map(Some).ok_or(rejected)
    }
}

/// lazygit's prompts, matched against what has been printed since the last line break.
static PROMPTS: LazyLock<Vec<(Option<Regex>, Credential)>> = LazyLock::new(|| {
    [
        (r"Password:", Credential::Password),
        (r".+'s password:", Credential::Password),
        (r"Password\s*for\s*'.+':", Credential::Password),
        (r"Username\s*for\s*'.+':", Credential::Username),
        (
            r"Enter\s*passphrase\s*for\s*key\s*'.+':",
            Credential::Passphrase,
        ),
        (r"Enter\s*PIN\s*for\s*.+\s*key\s*.+:", Credential::Pin),
        (r"Enter\s*PIN\s*for\s*'.+':", Credential::Pin),
        (r".*2FA Token.*", Credential::Token),
    ]
    .into_iter()
    .map(|(pattern, credential)| (Regex::new(pattern).ok(), credential))
    .collect()
});

/// Watches a command's output for a question for credentials.
#[derive(Default)]
struct PromptWatcher {
    line: String,
}

impl PromptWatcher {
    fn read(&mut self, output: &str) -> Option<Credential> {
        self.line.push_str(output);
        let asked = PROMPTS.iter().find_map(|(pattern, credential)| {
            pattern
                .as_ref()
                .filter(|pattern| pattern.is_match(&self.line))
                .map(|_| *credential)
        });
        if asked.is_some() {
            self.line.clear();
        } else if let Some(newline) = self.line.rfind('\n') {
            self.line.drain(..=newline);
        }
        asked
    }
}

impl Repo {
    /// `git fetch`, of every remote if `all`, as lazygit's `fetchCommandBuilder`.
    pub fn fetch_command(&self, all: bool) -> GitCommand {
        let mut args = vec!["fetch"];
        if all {
            args.push("--all");
        }
        args.push("--no-write-fetch-head");
        self.writing(&args)
    }

    /// `git pull` that doesn't stop for a merge message or a rebase's todo list, from `upstream`
    /// if given, which becomes the branch's. git's config says how to reconcile the two unless
    /// `reconcile` does.
    pub fn pull_command(
        &self,
        upstream: Option<&NewUpstream>,
        reconcile: Option<Reconcile>,
    ) -> GitCommand {
        let mut args = vec!["-c", "sequence.editor=:", "pull", "--no-edit"];
        args.extend(reconcile.map(|reconcile| match reconcile {
            Reconcile::Merge => "--no-rebase",
            Reconcile::Rebase => "--rebase",
        }));
        if let Some(upstream) = upstream {
            args.extend(["--set-upstream", &upstream.remote, &upstream.branch]);
        }
        self.writing(args)
    }

    /// How a pull went, given what it printed: `Diverged` if it has to be told more. Fails too
    /// where it stashed changes itself, as `merge.autoStash` or `rebase.autoStash` has it do, and
    /// some were only staged: git puts back only the files on disk, so the rest is kept in the
    /// stash.
    pub fn pulled(&self, printed: Result<String>) -> Result<()> {
        let (output, failed) = match printed {
            Ok(output) => (output, None),
            Err(error) => (format!("{error:#}"), Some(error)),
        };
        match (self.keep_only_staged(&output), failed) {
            (Ok(()), None) => Ok(()),
            (Ok(()), Some(_))
                if output.contains("Need to specify how to reconcile divergent branches") =>
            {
                Err(Diverged.into())
            }
            (Ok(()), Some(error)) | (Err(error), None) => Err(error),
            (Err(kept), Some(error)) => bail!("{error:#}\n\n{kept:#}"),
        }
    }

    fn keep_only_staged(&self, output: &str) -> Result<()> {
        let mut lines = output.lines();
        let Some(hash) = lines.find_map(|line| line.strip_prefix("Created autostash: ")) else {
            return Ok(());
        };
        // Empty for a submodule's, which isn't in this repository.
        let find = ["rev-parse", "--verify", "--quiet", hash];
        let stashed = self.reading(find).output()?.stdout;
        let stashed = stashed.to_str()?.trim();
        if stashed.is_empty() {
            return Ok(());
        }
        // git keeps it itself if it conflicted.
        let entries = self.reading(["stash", "list", "--format=%H"]).stdout()?;
        if entries.lines().any(|entry| entry == stashed.as_bytes())
            || self.only_staged_in(stashed)?.is_empty()
        {
            return Ok(());
        }
        let message = "Staged before pulling";
        self.run_git(&["stash", "store", "-m", message, stashed])?;
        bail!("Some staged changes are now only in the stash, as '{message}'.")
    }

    /// A push of local branch `branch` to `target`, forced to replace `lease` if given. Only the
    /// checked-out branch is left for `git push` to find where it goes, as lazygit leaves it.
    pub fn push(
        &self,
        branch: &str,
        lease: Option<&RemoteTip>,
        target: &PushTarget,
    ) -> Result<Push> {
        let checked_out = self.head()? == Head::Branch(branch.to_owned());
        // As lazygit's `PushCmdObj`.
        let mut args = vec!["push".to_owned()];
        // Without the commit, git would lease whatever was fetched last, which a fetch since the
        // user agreed may have changed.
        args.extend(lease.map(|tip| format!("--force-with-lease={}:{}", tip.of.branch, tip.hash)));
        let (to, named) = match target {
            PushTarget::Upstream => {
                if !checked_out && let Some(upstream) = self.refused_upstream(branch) {
                    bail!(
                        "Cannot push '{branch}' to '{upstream}', as their names differ. Unset its \
                         upstream to push it to another branch, or set push.default to 'upstream' \
                         in git's config to allow this."
                    );
                }
                let to = self.pushed_upstream(branch, checked_out);
                let named = to.is_some();
                // git would push the checked-out branch.
                ensure!(
                    checked_out || named,
                    "'{branch}' has no upstream to push to"
                );
                (to, named)
            }
            PushTarget::Current => {
                args.push("--set-upstream".to_owned());
                (self.pushed_current(branch), !checked_out)
            }
            PushTarget::New(upstream) => {
                args.push("--set-upstream".to_owned());
                let to = NewUpstream {
                    remote: upstream.remote.clone(),
                    branch: format!("refs/heads/{}", upstream.branch),
                };
                (Some(to), true)
            }
        };
        if named && let Some(to) = &to {
            args.extend([
                to.remote.clone(),
                format!("refs/heads/{branch}:{}", to.branch),
            ]);
        }
        Ok(Push {
            command: self.writing(args),
            find_tip: to.or_else(|| Some(lease?.of.clone())).map(|to| {
                let args = ["ls-remote", &to.remote, &to.branch];
                let command = self.reading(args);
                (to, command)
            }),
        })
    }

    /// The branch that `push.default: current` pushes `branch` to, by its full name on its remote.
    fn pushed_current(&self, branch: &str) -> Option<NewUpstream> {
        let direction = gix::remote::Direction::Push;
        let remote = self.repo.branch_remote_name(branch, direction);
        Some(NewUpstream {
            remote: match remote {
                Some(remote) => remote.as_bstr().to_string(),
                None => self.repo.remote_default_name(direction)?.to_string(),
            },
            branch: format!("refs/heads/{branch}"),
        })
    }

    /// Where to push `branch` by name. The checked-out branch is pushed by name only to an upstream
    /// that isn't stored here, as `git push` refuses where its name differs.
    fn pushed_upstream(&self, branch: &str, checked_out: bool) -> Option<NewUpstream> {
        let name = format!("refs/heads/{branch}");
        let name = name.as_bytes().as_bstr();
        if checked_out && (self.upstream(name).is_some() || !self.pushes_to_upstream(branch)?) {
            return None;
        }
        self.push_destination(branch)
    }

    /// Where `git push` pushes `branch` when checked out: to its upstream if it is fetched from the
    /// remote it is pushed to, and otherwise to a branch of the same name, by its full name on that
    /// remote.
    fn push_destination(&self, branch: &str) -> Option<NewUpstream> {
        let name = format!("refs/heads/{branch}");
        let direction = gix::remote::Direction::Push;
        let to = self.repo.branch_remote_name(branch, direction)?;
        Some(NewUpstream {
            remote: to.as_bstr().to_string(),
            branch: if self.pushes_to_upstream(branch)? {
                self.tracked(name.as_bytes().as_bstr())?.1
            } else {
                name
            },
        })
    }

    /// Whether `branch` is pushed to its upstream, or `None` where it has no remote.
    fn pushes_to_upstream(&self, branch: &str) -> Option<bool> {
        let remote = |direction| self.repo.branch_remote_name(branch, direction);
        let from = remote(gix::remote::Direction::Fetch)?;
        let to = remote(gix::remote::Direction::Push)?;
        Some(from == to && !self.pushes_to_current())
    }

    /// The upstream of `branch`, by its short name, if `git push` would refuse to push there for
    /// having another name, as it does unless `push.default` is `upstream`: a branch made from
    /// `origin/main` tracks it, and isn't meant to be pushed to it.
    fn refused_upstream(&self, branch: &str) -> Option<String> {
        let name = format!("refs/heads/{branch}");
        let upstream = self.upstream(name.as_bytes().as_bstr())?.to_string();
        let (_, there) = self.tracked(name.as_bytes().as_bstr())?;
        // `tracking` is git's old name for it.
        let allowed = self
            .repo
            .config_snapshot()
            .string("push.default")
            .is_some_and(|default| default == "upstream" || default == "tracking");
        (there != name && !allowed && self.pushes_to_upstream(branch)?)
            .then(|| short_ref_name(&upstream).to_owned())
    }

    /// The commit that pushing `branch` would replace, as `refs` has it stored, unless git would
    /// refuse to push it.
    pub(crate) fn stored_push_tip(&self, branch: &str, refs: &RefMap) -> Option<RemoteTip> {
        if self.refused_upstream(branch).is_some() {
            return None;
        }
        let of = self.push_destination(branch)?;
        let stored = if self.pushes_to_upstream(branch)? {
            self.upstream(format!("refs/heads/{branch}").as_bytes().as_bstr())?
        } else {
            format!("refs/remotes/{}/{branch}", of.remote).into()
        };
        let hash = refs.get(&stored)?.to_string();
        Some(RemoteTip { of, hash })
    }

    /// Makes `upstream` the upstream of local branch `branch`, or of the checked-out one.
    pub fn set_upstream(&self, branch: Option<&str>, upstream: &NewUpstream) -> Result<()> {
        let upstream = format!("--set-upstream-to=refs/remotes/{}", upstream.name());
        let mut args = vec!["branch", &upstream];
        args.extend(branch);
        self.run_git(&args)
    }

    /// Leaves local branch `branch` without an upstream.
    pub fn unset_upstream(&self, branch: &str) -> Result<()> {
        self.run_git(&["branch", "--unset-upstream", branch])
    }

    /// The first remote with the setting `key`, `remote.<name>.<key>`, of this repository. git
    /// reads it, as another program may have set it since the repository was opened.
    pub fn remote_with_setting(&self, key: &str) -> Result<Option<String>> {
        let pattern = format!(r"^remote\..*\.{key}$");
        let args = ["config", "--local", "--get-regexp", &pattern];
        let output = self.reading(args).output()?;
        // git exits with 1 when no key matches.
        if output.status.code() == Some(1) {
            return Ok(None);
        }
        let stdout = check_output(&args, output)?;
        Ok(stdout.lines().next().and_then(|line| {
            let setting = line.split_str(" ").next()?.to_str().ok()?;
            let remote = setting.strip_prefix("remote.")?.strip_suffix(key)?;
            Some(remote.strip_suffix('.')?.to_owned())
        }))
    }

    /// Gives `remote` the setting `key`, and takes it from any other remote.
    pub fn move_remote_setting(&self, remote: &str, key: &str, value: &str) -> Result<()> {
        while let Some(marked) = self.remote_with_setting(key)? {
            let key = format!("remote.{marked}.{key}");
            self.run_git(&["config", "--local", "--unset-all", &key])?;
        }
        let key = format!("remote.{remote}.{key}");
        self.run_git(&["config", "--local", &key, value])
    }

    /// Whether `git push` goes to a branch of the same name without an upstream, as
    /// `push.default: current` has it.
    pub fn pushes_to_current(&self) -> bool {
        self.repo
            .config_snapshot()
            .string("push.default")
            .is_some_and(|default| default == "current")
    }

    /// What fast-forwarding `branch` to its upstream takes, as lazygit's `PrepareFastForward`
    /// works it out before fetching: refused for a branch with no upstream, or one being rebased
    /// or bisected in a worktree, whose detached `HEAD` the update would move instead.
    pub fn plan_fast_forward(&self, branch: &str) -> Result<FastForward> {
        let to_upstream = self
            .to_upstream(branch)
            .context("Cannot fast-forward a branch with no upstream")?;
        let worktree = self
            .worktrees()?
            .into_iter()
            .find(|worktree| worktree.branch.as_deref() == Some(branch));
        if let Some(worktree) = worktree
            .as_ref()
            .filter(|worktree| worktree.rebasing_or_bisecting)
        {
            bail!(
                "Cannot fast-forward '{branch}' because it is being rebased or bisected in \
                 worktree {}",
                worktree.name
            );
        }
        Ok(FastForward {
            worktree: worktree.map(|worktree| worktree.path),
            ..to_upstream
        })
    }

    /// Bringing `branch`, checked out in no worktree, to its upstream, if it has one.
    fn to_upstream(&self, branch: &str) -> Option<FastForward> {
        let config = self.repo.config_snapshot();
        let setting = |key: &str| {
            let value = config.string(format!("branch.{branch}.{key}").as_str())?;
            Some(value.to_str_lossy().into_owned())
        };
        let merge = setting("merge")?;
        Some(FastForward {
            branch: branch.to_owned(),
            remote: setting("remote")?,
            remote_branch: merge
                .strip_prefix("refs/heads/")
                .unwrap_or(&merge)
                .to_owned(),
            worktree: None,
        })
    }

    /// Brings the local branches of `names`, or all of them, that are only behind their upstreams
    /// there, calling `started` first if there are any, as lazygit's `AutoForwardBranches`. The
    /// user didn't ask for it, so it leaves alone the branch checked out here, and any in another
    /// worktree that has changes or can't be moved.
    pub fn forward_behind(&self, names: Option<&[String]>, started: impl FnOnce()) -> Result<()> {
        let refs = self.refs()?;
        let mut behind = Vec::new();
        for branch in refs.local_branches() {
            if names.is_some_and(|names| !names.iter().any(|name| name == branch)) {
                continue;
            }
            let Some(to_upstream) = self.to_upstream(branch) else {
                continue;
            };
            let tip = refs.commit(&format!("refs/heads/{branch}"));
            let upstream = refs.commit(&to_upstream.upstream_ref());
            if let (Some(tip), Some(upstream)) = (tip, upstream)
                && tip != upstream
                && self.repo.is_ancestor(tip, upstream)?
            {
                behind.push(to_upstream);
            }
        }
        // Most fetches find none, and a repository may have many worktrees to look through.
        if behind.is_empty() {
            return Ok(());
        }
        let worktrees = self.worktrees()?;
        let mut forwards = Vec::new();
        for forward in behind {
            let branch = Some(forward.branch.as_str());
            let worktree = (worktrees.iter()).find(|worktree| worktree.branch.as_deref() == branch);
            if let Some(worktree) = worktree
                && (worktree.current
                    || worktree.rebasing_or_bisecting
                    || worktree.missing
                    || Repo::open(&worktree.path, &self.git)?.has_changes_to_tracked_files()?)
            {
                continue;
            }
            forwards.push(FastForward {
                worktree: worktree.map(|worktree| worktree.path.clone()),
                ..forward
            });
        }
        if forwards.is_empty() {
            return Ok(());
        }
        started();
        let failures: Vec<String> = (forwards.into_iter())
            .filter_map(|forward| self.fast_forward(&[forward]).err())
            .map(|error| format!("{error:#}"))
            .collect();
        ensure!(failures.is_empty(), "{}", failures.join("\n"));
        Ok(())
    }

    /// The commits of the checked-out branch that its upstream doesn't have, to move to a branch off
    /// `base`, if given, which may have some of them. A merge stands for the commits it merged.
    pub fn unpushed(&self, base: Option<&str>) -> Result<Unpushed> {
        let Head::Branch(branch) = self.head()? else {
            bail!("Cannot move commits from a detached head");
        };
        let upstream = format!("{branch}@{{upstream}}^{{commit}}");
        let upstream = self
            .reading(["rev-parse", "--verify", "--quiet", &upstream])
            .line();
        let (Ok(upstream), Some(head)) = (upstream, self.head_id()?) else {
            bail!("Cannot move commits from a branch that has no upstream branch");
        };
        let upstream = ObjectId::from_hex(upstream.as_bytes())?;
        if !self.repo.is_ancestor(upstream, head)? {
            bail!("Cannot move commits from a branch that is behind its upstream branch");
        }
        let excluded: Vec<String> = [Some(upstream.to_string()), base.map(str::to_owned)]
            .into_iter()
            .flatten()
            .map(|commit| format!("^{commit}"))
            .collect();
        let mut args = vec!["rev-list", "--first-parent", "--reverse", "HEAD"];
        args.extend(excluded.iter().map(String::as_str));
        args.push("--");
        let hashes = self.reading(&args).stdout()?;
        ensure!(
            head != upstream && (base.is_none() || !hashes.trim().is_empty()),
            "There are no unpushed commits to move to a new branch"
        );
        Ok(Unpushed {
            hashes: hashes
                .lines()
                .map(|hash| hash.to_str_lossy().into_owned())
                .collect(),
            branch,
            head: head.to_string(),
            upstream: upstream.to_string(),
        })
    }

    /// Checks out a new branch `name`, tracking nothing, at `base` or else `HEAD`, and takes the
    /// branch that was checked out back to its upstream, without what was `unpushed`. Checks out only
    /// with no more to lose than is `accepted`.
    pub fn leave_unpushed(
        &self,
        unpushed: &Unpushed,
        name: &str,
        base: Option<&str>,
        accepted: &[DiscardLoss],
    ) -> Result<()> {
        match base {
            Some(base) => {
                self.run_checkout(&["--no-track", "-b", name, base, "--"], base, accepted)?;
            }
            None => self.run_git(&["checkout", "--no-track", "-b", name, "--"])?,
        }
        self.run_git(&[
            "update-ref",
            "-m",
            &format!("poorgit: move commits to {name}"),
            &format!("refs/heads/{}", unpushed.branch),
            &unpushed.upstream,
            &unpushed.head,
        ])
    }

    /// Fetches the upstreams of `fast_forwards`' branches, a command for each remote, as lazygit's
    /// `fetchUpstreamBranches`: the explicit destination and the leading `+` update the
    /// remote-tracking branch even where the branch on the remote was rewritten, whatever the
    /// remote's fetch refspec says.
    pub fn fetch_upstreams_commands(&self, fast_forwards: &[FastForward]) -> Vec<GitCommand> {
        let remotes = distinct(
            fast_forwards
                .iter()
                .map(|fast_forward| fast_forward.remote.as_str()),
        );
        remotes
            .iter()
            .map(|remote| {
                let refspecs = fast_forwards
                    .iter()
                    .filter(|fast_forward| fast_forward.remote == *remote)
                    .map(|fast_forward| {
                        format!(
                            "+refs/heads/{}:{}",
                            fast_forward.remote_branch,
                            fast_forward.upstream_ref()
                        )
                    });
                let args = ["fetch", "--no-write-fetch-head", remote].map(String::from);
                self.writing(args.into_iter().chain(refspecs))
            })
            .collect()
    }

    /// `git push --delete` of `branches`, a command for each remote.
    pub fn delete_remote_branches_commands(&self, branches: &[NewUpstream]) -> Vec<GitCommand> {
        let remotes = distinct(branches.iter().map(|branch| branch.remote.as_str()));
        remotes
            .iter()
            .map(|remote| {
                let refs = branches
                    .iter()
                    .filter(|branch| branch.remote == *remote)
                    .map(|branch| format!("refs/heads/{}", branch.branch));
                let args = ["push", remote, "--delete"].map(String::from);
                self.writing(args.into_iter().chain(refs))
            })
            .collect()
    }

    /// Moves the branches to their upstreams, fetched, as lazygit's `planForwardingBranch` and
    /// `forwardBranches`: forward where one is behind, or to an upstream that was rewritten as
    /// long as that loses none of its own commits and none of its worktree's changes. Each is
    /// checked before any moves, so that one refused leaves the others alone too; one failing
    /// to move doesn't stop the rest.
    pub fn fast_forward(&self, fast_forwards: &[FastForward]) -> Result<()> {
        let refs = self.refs()?;
        let behind = fast_forwards
            .iter()
            .map(|fast_forward| self.check_fast_forward(fast_forward, &refs))
            .collect::<Result<Vec<_>>>()?;
        let failures: Vec<String> = fast_forwards
            .iter()
            .zip(behind)
            .filter_map(|(fast_forward, behind)| self.move_to_upstream(fast_forward, behind).err())
            .map(|error| format!("{error:#}"))
            .collect();
        if !failures.is_empty() {
            bail!("{}", failures.join("\n"));
        }
        Ok(())
    }

    /// Whether the branch is behind its upstream, failing if it can't be brought there.
    fn check_fast_forward(&self, fast_forward: &FastForward, refs: &Refs) -> Result<bool> {
        let FastForward {
            branch, worktree, ..
        } = fast_forward;
        let branch_ref = format!("refs/heads/{branch}");
        let upstream = fast_forward.upstream_ref();
        let behind = match (refs.commit(&branch_ref), refs.commit(&upstream)) {
            (Some(branch), Some(upstream)) => self.repo.is_ancestor(branch, upstream)?,
            _ => false,
        };
        if !behind {
            if self.has_commits_never_on(&branch_ref, &upstream)? {
                bail!(
                    "Cannot fast-forward '{branch}' because it has commits which were never on \
                     its remote branch"
                );
            }
            if let Some(worktree) = worktree {
                let worktree = Repo::open(worktree, &self.git)?;
                if worktree.has_changes_to_tracked_files()? {
                    bail!(
                        "Cannot fast-forward '{branch}' because the worktree it is checked out in \
                         has uncommitted changes"
                    );
                }
                for loss in worktree.losses_restoring(&upstream)? {
                    if let DiscardLoss::Ignored(paths) = loss {
                        bail!(
                            "Cannot fast-forward '{branch}' because it would overwrite {}, which \
                             git ignores",
                            paths.join(", ")
                        );
                    }
                }
            }
        }
        Ok(behind)
    }

    /// Moves the branch to its upstream, checked by `check_fast_forward`.
    fn move_to_upstream(&self, fast_forward: &FastForward, behind: bool) -> Result<()> {
        let branch_ref = format!("refs/heads/{}", fast_forward.branch);
        let upstream = fast_forward.upstream_ref();
        match &fast_forward.worktree {
            // A branch checked out nowhere is nothing but a ref to move.
            None => {
                let old = self.ref_id(&branch_ref)?;
                self.writing([
                    "update-ref",
                    "-m",
                    "poorgit: update to upstream branch",
                    &branch_ref,
                    &upstream,
                    &old,
                ])
                .stdout()?;
            }
            // One checked out moves its worktree's files with it.
            Some(worktree) => {
                let mut args = Vec::new();
                if behind {
                    args.extend(["merge", "--ff-only", "--no-overwrite-ignore"]);
                    args.extend(Repo::open(worktree, &self.git)?.without_losing_staged()?);
                } else {
                    args.extend(["reset", "--keep"]);
                }
                args.push(&upstream);
                self.git.writing(worktree, args).run()?;
            }
        }
        Ok(())
    }

    /// Whether `branch_ref` has commits that `upstream_ref` never had, by its reflog, as
    /// lazygit's `HasLocalOnlyCommits`. Without a reflog, every commit not on it now counts.
    fn has_commits_never_on(&self, branch_ref: &str, upstream_ref: &str) -> Result<bool> {
        let mut args: Vec<String> = vec![
            "rev-list".into(),
            "--max-count=1".into(),
            // A value from long ago may be gone, from a partial clone say; leaving it out only
            // excludes fewer commits.
            "--ignore-missing".into(),
            branch_ref.into(),
            format!("^{upstream_ref}"),
        ];
        args.extend(
            self.previous_values(upstream_ref)
                .into_iter()
                .map(|value| format!("^{value}")),
        );
        args.push("--".into());
        Ok(!self.reading(&args).stdout()?.trim().is_empty())
    }

    /// The values `reference` had before its current one, as far back as its reflog goes, as
    /// lazygit's `previousUpstreamValues`; none without a reflog.
    fn previous_values(&self, reference: &str) -> Vec<String> {
        let Ok(log) = self
            .reading(["reflog", "show", "--format=%H", reference])
            .stdout()
        else {
            return Vec::new();
        };
        // Each entry is a value the ref was updated to.
        let mut values: Vec<String> = log
            .lines()
            .filter(|line| !line.is_empty())
            .map(|line| line.to_str_lossy().into_owned())
            .collect();
        // The value before the oldest entry can only be named by counting back to it, and is
        // missing where that entry created the ref.
        if let Ok(before) = self
            .reading([
                "rev-parse",
                "-q",
                "--verify",
                format!("{reference}@{{{}}}", values.len()).as_str(),
            ])
            .stdout()
        {
            values.push(before.trim().to_str_lossy().into_owned());
        }
        values
    }

    /// Whether tracked files, in the working tree or the index, differ from `HEAD`, leaving out
    /// submodules, as lazygit's `HasChangesToTrackedFiles`.
    pub fn has_changes_to_tracked_files(&self) -> Result<bool> {
        let status = self
            .reading([
                "status",
                "--porcelain",
                "--untracked-files=no",
                "--ignore-submodules",
            ])
            .stdout()?;
        Ok(!status.trim().is_empty())
    }

    pub fn add_remote(&self, name: &str, url: &str) -> Result<()> {
        self.run_git(&["remote", "add", name, url])
    }

    pub fn remove_remote(&self, name: &str) -> Result<()> {
        self.run_git(&["remote", "remove", name])
    }

    /// Renames remote `name` to `new_name`, if that differs, and points it at `url`.
    pub fn edit_remote(&self, name: &str, new_name: &str, url: &str) -> Result<()> {
        if name != new_name {
            self.run_git(&["remote", "rename", name, new_name])?;
        }
        self.run_git(&["remote", "set-url", new_name, url])
    }

    /// `git fetch` of `remote` alone.
    pub fn fetch_remote_command(&self, remote: &str) -> GitCommand {
        self.writing(["fetch", "--no-write-fetch-head", remote])
    }
}

/// The commits of a branch that its upstream doesn't have, as `Repo::unpushed` found them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unpushed {
    /// Oldest first.
    pub hashes: Vec<String>,
    branch: String,
    head: String,
    upstream: String,
}

/// A local branch to bring to its upstream, as `Repo::plan_fast_forward` found it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FastForward {
    pub branch: String,
    remote: String,
    /// Its upstream's name on the remote.
    remote_branch: String,
    /// The working tree it is checked out in, if any.
    worktree: Option<PathBuf>,
}

impl FastForward {
    fn upstream_ref(&self) -> String {
        format!("refs/remotes/{}/{}", self.remote, self.remote_branch)
    }
}

impl GitCommand {
    /// The command to run in a pty.
    pub fn pty_command(&self) -> CommandBuilder {
        let mut command = pty::command(self.git.path());
        command.args(&self.args);
        command.cwd(&self.workdir);
        for (name, value) in &self.env {
            command.env(name, value);
        }
        command
    }

    /// Runs the command in a pty, so that git and ssh ask for credentials there, and answers
    /// each question with what `ask` gives, or stops the command if it gives nothing. Gives what the
    /// command printed, or fails with it.
    pub fn run_with_credentials(
        &self,
        ask: impl FnMut(Credential) -> Option<String>,
    ) -> Result<String> {
        self.run_stoppable(&Stopper::default(), ask)
    }

    /// As `run_with_credentials`, failing if `stopper` stops it.
    pub fn run_stoppable(
        &self,
        stopper: &Stopper,
        mut ask: impl FnMut(Credential) -> Option<String>,
    ) -> Result<String> {
        self.log();
        let mut command = self.pty_command();
        // The questions are recognised in English.
        for (name, value) in ENGLISH {
            command.env(name, value);
        }
        let mut pty = Pty::spawn(command, 24, 200)
            .with_context(|| format!("couldn't run {}", self.display()))?;
        let running = stopper.started(pty.process_group());
        let mut writer = pty.take_writer()?;
        let mut watcher = PromptWatcher::default();
        let mut output = Vec::new();
        let mut log = command_log::Output::new(self.output_log());
        // A program that asks without turning the terminal's echo off prints what is typed.
        let mut secrets = Vec::new();
        let mut buffer = [0; 4096];
        loop {
            let read = pty.read(&mut buffer).context("reading git's output")?;
            if read == 0 {
                break;
            }
            let chunk = buffer.get(..read).unwrap_or_default();
            output.extend_from_slice(chunk);
            log.write(chunk, &secrets);
            let Some(credential) = watcher.read(&String::from_utf8_lossy(chunk)) else {
                continue;
            };
            match ask(credential) {
                Some(answer) => {
                    writer.write_all(format!("{answer}\n").as_bytes())?;
                    if credential.is_secret() && !answer.is_empty() {
                        secrets.push(answer);
                    }
                }
                None => {
                    pty.kill()?;
                    pty.close()?;
                    bail!("{} needs credentials to run", self.display());
                }
            }
        }
        log.finish(&secrets);
        // Once it has been waited for, another process may be given its id.
        drop(running);
        let status = pty.wait()?;
        let output = command_log::plain(&String::from_utf8_lossy(&output));
        let output = command_log::masked(&shown_output(&output), &secrets);
        if !status.success() {
            if output.is_empty() {
                bail!("{} failed: {status}", self.display());
            }
            bail!("{output}");
        }
        Ok(output)
    }
}

/// What merging two commits gives.
pub(crate) struct MergedTree {
    pub hash: String,
    /// The files that conflict, which have conflict markers in the tree.
    pub conflicts: BTreeSet<BString>,
}

impl Commands {
    /// The commit that `base` and `head`, the commits of a pull request, both come from, which
    /// is where GitHub starts its diff. Either that is missing is fetched from `remote` first,
    /// and kept by no ref, along with `base_tip` for a `fetch_conflicts` to come.
    pub fn fetch_merge_base(
        &self,
        remote: &str,
        base: &str,
        head: &str,
        base_tip: Option<&str>,
        ask: impl FnMut(Credential) -> Option<String>,
    ) -> Result<String> {
        if let Ok(found) = self.merge_base(base, head) {
            return Ok(found);
        }
        self.fetch_commits(remote, [base, head].into_iter().chain(base_tip), ask)?;
        self.merge_base(base, head)
            .with_context(|| format!("found no commit that {base} and {head} both come from"))
    }

    /// The files that conflict in merging `head`, a pull request's, into `base`, the tip of the
    /// branch it goes into, found without a working tree. Either that is missing is fetched, as
    /// for `fetch_merge_base`. Needs git 2.38.
    pub fn fetch_conflicts(
        &self,
        remote: &str,
        base: &str,
        head: &str,
        ask: impl FnMut(Credential) -> Option<String>,
    ) -> Result<BTreeSet<BString>> {
        if let Ok(found) = self.conflicts(base, head) {
            return Ok(found);
        }
        self.fetch_commits(remote, [base, head], ask)?;
        self.conflicts(base, head)
    }

    pub(crate) fn fetch_commits<'a>(
        &self,
        remote: &'a str,
        commits: impl IntoIterator<Item = &'a str>,
        ask: impl FnMut(Credential) -> Option<String>,
    ) -> Result<()> {
        let args = ["fetch", "--no-write-fetch-head", "--no-tags", remote];
        self.writing(args.into_iter().chain(commits))
            .run_with_credentials(ask)?;
        Ok(())
    }

    fn conflicts(&self, base: &str, head: &str) -> Result<BTreeSet<BString>> {
        Ok(self.merge_tree(&[base, head])?.conflicts)
    }

    /// Merges the commits that `args` ends with, without a working tree. Needs git 2.38.
    pub(crate) fn merge_tree(&self, args: &[&str]) -> Result<MergedTree> {
        let options = [
            "merge-tree",
            "--write-tree",
            "--name-only",
            "--no-messages",
            "-z",
        ];
        let command = self.reading(options.iter().chain(args));
        let output = command.output()?;
        // git exits with 1 for conflicts, but for a commit it lacks too, then without a tree.
        let has_merged = output.status.code() == Some(1) && !output.stdout.is_empty();
        let merged = if has_merged {
            output.stdout
        } else {
            check_output(&command.args, output)?
        };
        let mut parts = nul_separated(&merged);
        let hash = parts.next().context("git merge-tree gave no tree")?;
        Ok(MergedTree {
            hash: hash.to_str()?.to_owned(),
            conflicts: parts.map(BString::from).collect(),
        })
    }

    pub(crate) fn merge_base(&self, base: &str, head: &str) -> Result<String> {
        let found = self.reading(["merge-base", base, head]).stdout()?;
        Ok(found.to_str()?.trim().to_owned())
    }
}

/// `remotes` without repeats, in the order they first come.
fn distinct<'a>(remotes: impl IntoIterator<Item = &'a str>) -> Vec<&'a str> {
    let mut distinct = Vec::new();
    for remote in remotes {
        if !distinct.contains(&remote) {
            distinct.push(remote);
        }
    }
    distinct
}

/// Output as a terminal would leave it: each line as last overwritten after a carriage
/// return, as git's progress lines are.
fn shown_output(output: &str) -> String {
    output
        .split('\n')
        .map(|line| {
            let line = line.strip_suffix('\r').unwrap_or(line);
            line.rsplit('\r').next().unwrap_or(line)
        })
        .collect::<Vec<_>>()
        .join("\n")
        .trim()
        .to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::open_repo;
    use pretty_assertions::assert_eq;

    fn args(commands: &[GitCommand]) -> Vec<String> {
        commands
            .iter()
            .map(|command| {
                command
                    .args
                    .join(std::ffi::OsStr::new(" "))
                    .to_string_lossy()
                    .into_owned()
            })
            .collect()
    }

    #[test]
    fn fetches_each_remote_once_however_its_branches_are_ordered() -> Result<()> {
        let fast_forward = |branch: &str, remote: &str| FastForward {
            branch: branch.into(),
            remote: remote.into(),
            remote_branch: branch.into(),
            worktree: None,
        };
        let dir = tempfile::tempdir()?;
        gix::init(dir.path())?;
        let repo = open_repo(dir.path())?;
        let plans = [
            fast_forward("a", "origin"),
            fast_forward("b", "fork"),
            fast_forward("c", "origin"),
        ];
        assert_eq!(
            args(&repo.fetch_upstreams_commands(&plans)),
            [
                "fetch --no-write-fetch-head origin +refs/heads/a:refs/remotes/origin/a \
                 +refs/heads/c:refs/remotes/origin/c",
                "fetch --no-write-fetch-head fork +refs/heads/b:refs/remotes/fork/b",
            ]
        );
        Ok(())
    }

    #[test]
    fn deletes_each_remotes_branches_at_once() -> Result<()> {
        let upstream = |remote: &str, branch: &str| NewUpstream {
            remote: remote.into(),
            branch: branch.into(),
        };
        let dir = tempfile::tempdir()?;
        gix::init(dir.path())?;
        let repo = open_repo(dir.path())?;
        let branches = [
            upstream("origin", "a"),
            upstream("fork", "b"),
            upstream("origin", "c"),
        ];
        assert_eq!(
            args(&repo.delete_remote_branches_commands(&branches)),
            [
                "push origin --delete refs/heads/a refs/heads/c",
                "push fork --delete refs/heads/b",
            ]
        );
        Ok(())
    }

    #[test]
    fn recognises_lazygits_prompts_even_in_pieces() {
        let mut watcher = PromptWatcher::default();
        assert_eq!(watcher.read("Cloning...\nUsername for 'https://"), None);
        assert_eq!(watcher.read("example.com': "), Some(Credential::Username));
        assert_eq!(
            watcher.read("Password for 'https://me@example.com': "),
            Some(Credential::Password)
        );
        assert_eq!(
            watcher.read("Enter passphrase for key '/home/me/.ssh/id_ed25519': "),
            Some(Credential::Passphrase)
        );
        assert_eq!(watcher.read("remote: Counting objects\n"), None);
    }

    #[test]
    fn finds_the_remote_with_a_setting() -> Result<()> {
        let dir = tempfile::tempdir()?;
        crate::test_support::git(dir.path(), &["init", "-q"])?;
        let repo = open_repo(dir.path())?;
        assert_eq!(repo.remote_with_setting("gh-resolved")?, None);
        repo.move_remote_setting("my.upstream", "gh-resolved", "base")?;
        assert_eq!(
            repo.remote_with_setting("gh-resolved")?,
            Some("my.upstream".into())
        );
        assert_eq!(repo.remote_with_setting("resolved")?, None);
        repo.move_remote_setting("origin", "gh-resolved", "base")?;
        assert_eq!(
            repo.remote_with_setting("gh-resolved")?,
            Some("origin".into()),
            "only the last one marked"
        );
        Ok(())
    }

    #[test]
    fn shows_progress_lines_as_last_written() {
        assert_eq!(
            shown_output("Counting: 10%\rCounting: 100%, done.\r\nerror: rejected\r\n"),
            "Counting: 100%, done.\nerror: rejected"
        );
    }
}

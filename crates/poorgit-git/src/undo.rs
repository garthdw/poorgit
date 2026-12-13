//! Undo and redo through the reflog, as lazygit's `undo_controller.go`: the reflog is read
//! from the newest entry for the last action of the user's not yet undone, counting the undos
//! and redos marked in it on the way. Unlike lazygit, which passes over merges, cherry-picks and
//! the like to undo what came before them, dropping their commits too, these are undone as well.

use std::collections::BTreeSet;
use std::sync::LazyLock;

use anyhow::{Result, bail};
use gix::bstr::BString;
use regex::Regex;

use crate::discard::nul_separated;
use crate::{ReflogEntry, Repo, ResetMode, short_hash};

/// What git records an undo and a redo as in the reflog. lazygit's markers, so that undoing in
/// one carries on from where the other left off.
const UNDO_ACTION: &str = "[lazygit undo]";
const REDO_ACTION: &str = "[lazygit redo]";

/// What undoing or redoing to `to` stashes the changes as.
pub(crate) fn stash_message(to: &str) -> String {
    format!("Auto-stashing changes for undoing to {}", short_hash(to))
}

/// An action of the user's, as the reflog records it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    /// `HEAD` moved from one branch or commit to another.
    Checkout {
        from: String,
        to: String,
    },
    Commit {
        from: String,
        to: String,
    },
    Reset {
        from: String,
        to: String,
    },
    /// `HEAD` moved from one commit to another in any other way, such as a merge, cherry-pick or
    /// pull, or a rebase from start to finish.
    Move {
        from: String,
        to: String,
    },
}

/// What undoing or redoing takes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    /// A soft reset to the commit, keeping what was committed staged.
    SoftReset(String),
    /// A hard reset to the commit, the changes to tracked files stashed around it.
    HardReset(String),
    /// Undoes or redoes a reset, whose mode the reflog doesn't record.
    ResetBack(String),
    Checkout(String),
}

impl Repo {
    /// Takes `step`, marked in the reflog as an undo, or as a redo if `redo`.
    pub fn take_undo_step(&self, step: &Step, redo: bool) -> Result<()> {
        // The reflog doesn't tell a rebase under way from a finished one.
        self.check_nothing_under_way()?;
        let action = if redo { REDO_ACTION } else { UNDO_ACTION };
        match step {
            Step::SoftReset(to) => self.reset(to, ResetMode::Soft, Some(action)),
            Step::HardReset(to) => {
                self.check_overwrites_nothing(to)?;
                self.with_auto_stash(&stash_message(to), || {
                    self.reset(to, ResetMode::Hard, Some(action))
                })
            }
            Step::ResetBack(to) => {
                if self.keeps_files_resetting_back(to)? {
                    self.reset(to, ResetMode::Soft, Some(action))
                } else {
                    self.take_undo_step(&Step::HardReset(to.clone()), redo)
                }
            }
            Step::Checkout(to) => self.checkout_for(to, action),
        }
    }

    /// Whether resetting back to `to` is to leave the files alone, as the reset from there did, in
    /// which case the index is made ready for it. Fails where that can't be told from the files
    /// without risking changes made to them since.
    fn keeps_files_resetting_back(&self, to: &str) -> Result<bool> {
        let between = ["diff-tree", "-r", "-z", "--no-renames", "--name-only"];
        let between = self.git_stdout(&[&between[..], &["HEAD", to, "--"]].concat())?;
        let paths: Vec<BString> = nul_separated(&between).map(BString::from).collect();
        let on_disk = [
            self.changed_from("HEAD", &paths)?,
            self.changed_from(to, &paths)?,
        ];
        let in_index = [self.staged_against("HEAD")?, self.staged_against(to)?];
        let mut kept = false;
        let mut taken_back = false;
        let mut changed = None;
        for path in &paths {
            let [disk_changed, disk_lacks] = on_disk.each_ref().map(|paths| paths.contains(path));
            let [staged, index_lacks] = in_index.each_ref().map(|paths| paths.contains(path));
            if disk_changed && !disk_lacks || !index_lacks {
                kept = true;
            } else if !disk_changed && !staged {
                taken_back = true;
            }
            if disk_changed && disk_lacks || staged && index_lacks {
                changed = Some(path);
            }
        }
        let keeps = !taken_back && (kept || paths.is_empty());
        if keeps {
            let unstaged: Vec<&BString> = paths
                .iter()
                .filter(|path| !in_index[0].contains(*path))
                .collect();
            self.git_on_paths(&["reset", "--quiet", to, "--"], &unstaged)?;
        } else if let Some(path) = changed {
            bail!(
                "{path} has changed since, and resetting back could conflict with that. Stash it \
                 first, or reset to {} from the reflog, choosing how.",
                short_hash(to)
            );
        }
        Ok(keeps)
    }

    /// The files that the index has otherwise than `commit`.
    fn staged_against(&self, commit: &str) -> Result<BTreeSet<BString>> {
        let staged = self.git_stdout(&[
            "diff-index",
            "--cached",
            "-z",
            "--no-renames",
            "--name-only",
            "--ignore-submodules=none",
            "--ita-invisible-in-index",
            commit,
            "--",
        ])?;
        Ok(nul_separated(&staged).map(BString::from).collect())
    }
}

/// lazygit's patterns for the reflog entries it recognises.
static PATTERNS: LazyLock<Option<Patterns>> = LazyLock::new(|| {
    Some(Patterns {
        undo: Regex::new(r"^\[lazygit undo\]").ok()?,
        redo: Regex::new(r"^\[lazygit redo\]").ok()?,
        checkout: Regex::new(r"^checkout: moving from ([\S]+) to ([\S]+)").ok()?,
        commit: Regex::new(r"^commit").ok()?,
        reset: Regex::new(r"^reset: moving to").ok()?,
        // A pull that rebases begins with its arguments, and one continued ends as a rebase. The
        // first step named is git's, as the commit's subject follows it. A commit that a rebase
        // keeps as it is has no step named, and a pull that is no rebase does a `Fast-forward`.
        rebase_step: Regex::new(r"^(?:rebase|pull)\b.*?(?: \(([\w-]+)\): |: fast-forward$)")
            .ok()?,
    })
});

struct Patterns {
    undo: Regex,
    redo: Regex,
    checkout: Regex,
    commit: Regex,
    reset: Regex,
    rebase_step: Regex,
}

/// What undoing the last action takes, and the action, or `None` if there is nothing to undo.
pub fn undo(reflog: &[ReflogEntry]) -> Option<(Step, Action)> {
    let action = find_action(reflog, |counter| (counter == 0).then_some(true))?;
    let step = match &action {
        Action::Commit { from, .. } => Step::SoftReset(from.clone()),
        Action::Reset { from, .. } => Step::ResetBack(from.clone()),
        Action::Move { from, .. } => Step::HardReset(from.clone()),
        Action::Checkout { from, .. } => Step::Checkout(from.clone()),
    };
    Some((step, action))
}

/// What redoing the last action undone takes, and the action, or `None` if nothing is undone.
pub fn redo(reflog: &[ReflogEntry]) -> Option<(Step, Action)> {
    let action = find_action(reflog, |counter| match counter {
        0 => Some(false),
        counter if counter > 1 => None,
        _ => Some(true),
    })?;
    let step = match &action {
        // Undoing a commit is a reset too.
        Action::Commit { to, .. } | Action::Reset { to, .. } => Step::ResetBack(to.clone()),
        Action::Move { to, .. } => Step::HardReset(to.clone()),
        Action::Checkout { to, .. } => Step::Checkout(to.clone()),
    };
    Some((step, action))
}

/// lazygit's `parseReflogForActions`: walks the reflog keeping count of undos less redos less
/// actions passed, and asks `wanted` of each action of the user's whether it is the one, not,
/// or none at all. A rebase under way looks finished where it has got to, as one of a detached
/// `HEAD` is.
fn find_action(reflog: &[ReflogEntry], wanted: impl Fn(i64) -> Option<bool>) -> Option<Action> {
    let patterns = PATTERNS.as_ref()?;
    let mut counter = 0;
    let mut rebase_finished: Option<&str> = None;
    // Renaming the checked-out branch records that it was gone in between.
    let mut entries = reflog
        .iter()
        .filter(|entry| entry.hash.bytes().any(|digit| digit != b'0'))
        .peekable();
    while let Some(entry) = entries.next() {
        let from = entries
            .peek()
            .map_or_else(String::new, |entry| entry.hash.clone());
        let to = entry.hash.clone();
        let message = entry.message.as_str();
        let rebase_step = patterns
            .rebase_step
            .captures(message)
            .map(|captures| captures.get(1).map_or("", |step| step.as_str()));
        let action = if let Some(finished) = rebase_finished {
            if rebase_step != Some("start") {
                continue;
            }
            rebase_finished = None;
            Action::Move {
                from,
                to: finished.to_owned(),
            }
        } else if patterns.undo.is_match(message) {
            counter += 1;
            continue;
        } else if patterns.redo.is_match(message) {
            counter -= 1;
            continue;
        } else if let Some(step) = rebase_step {
            // One of a detached `HEAD` ends without an entry saying so.
            if step != "start" {
                rebase_finished = Some(&entry.hash);
                continue;
            }
            Action::Move { from, to }
        } else if let Some(captures) = patterns.checkout.captures(message) {
            Action::Checkout {
                from: captures.get(1)?.as_str().to_owned(),
                to: captures.get(2)?.as_str().to_owned(),
            }
        } else if patterns.commit.is_match(message) {
            Action::Commit { from, to }
        } else if patterns.reset.is_match(message) {
            Action::Reset { from, to }
        } else {
            Action::Move { from, to }
        };
        let (Action::Checkout { from, to }
        | Action::Commit { from, to }
        | Action::Reset { from, to }
        | Action::Move { from, to }) = &action;
        // Going from one place to the same place is no action, and the first commit has
        // nowhere to go back to.
        if from == to || from.is_empty() {
            continue;
        }
        match wanted(counter) {
            Some(true) => return Some(action),
            Some(false) => return None,
            None => counter -= 1,
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{ISOLATED, git};
    use anyhow::Context as _;
    use pretty_assertions::assert_eq;

    /// A repository with `file` committed, then changed, after its changes were stashed once.
    fn with_a_stash() -> Result<(tempfile::TempDir, Repo)> {
        let dir = tempfile::tempdir()?;
        let path = dir.path();
        git(path, &["init", "-q", "-b", "main"])?;
        git(path, &["config", "user.name", "poorgit"])?;
        git(path, &["config", "user.email", "poorgit@example.com"])?;
        std::fs::write(path.join("file"), "one\n")?;
        git(path, &["add", "."])?;
        git(path, &["commit", "-q", "-m", "one"])?;
        std::fs::write(path.join("file"), "stashed\n")?;
        git(path, &["stash", "push", "-q", "-m", "mine"])?;
        let repo = Repo::open(path)?;
        Ok((dir, repo))
    }

    #[test]
    fn pops_no_stash_entry_but_its_own() -> Result<()> {
        let (dir, repo) = with_a_stash()?;
        let path = dir.path();
        let library = tempfile::tempdir()?;
        git(library.path(), &["init", "-q"])?;
        git(
            library.path(),
            &["commit", "-q", "--allow-empty", "-m", "one"],
        )?;
        let url = library.path().display().to_string();
        git(path, &["submodule", "--quiet", "add", &url, "lib"])?;
        git(path, &["commit", "-q", "-m", "two"])?;
        git(
            &path.join("lib"),
            &["commit", "-q", "--allow-empty", "-m", "new"],
        )?;
        let head = git(path, &["rev-parse", "HEAD"])?.trim().to_owned();
        repo.take_undo_step(&Step::HardReset(head), false)?;
        assert_eq!(git(path, &["stash", "list"])?.lines().count(), 1);
        Ok(())
    }

    #[test]
    fn puts_back_what_it_stashed_where_it_fails() -> Result<()> {
        let (dir, repo) = with_a_stash()?;
        let path = dir.path();
        std::fs::write(path.join("file"), "changed\n")?;
        let undone = repo.take_undo_step(&Step::Checkout("gone".into()), false);
        assert!(undone.is_err());
        assert_eq!(std::fs::read_to_string(path.join("file"))?, "changed\n");
        assert_eq!(git(path, &["stash", "list"])?.lines().count(), 1);
        Ok(())
    }

    /// Resets past the commit that adds `new` and changes `file`, as `mode` says, then runs
    /// `change`, a shell script, and undoes the reset. Gives both files and the status, and the
    /// outcome.
    fn reset_then(mode: &str, change: &str) -> Result<([String; 3], Result<()>)> {
        let (dir, repo) = with_a_stash()?;
        let path = dir.path();
        std::fs::write(path.join("file"), "two\n")?;
        std::fs::write(path.join("new"), "two\n")?;
        git(path, &["add", "."])?;
        git(path, &["commit", "-q", "-m", "two"])?;
        git(path, &["reset", "-q", mode, "HEAD~"])?;
        run(path, change)?;
        let (step, _) = undo(&repo.reflog("HEAD")?).context("nothing to undo")?;
        let undone = repo.take_undo_step(&step, false);
        let read = |name| std::fs::read_to_string(path.join(name)).unwrap_or_default();
        let status = git(path, &["status", "--porcelain"])?;
        assert_eq!(git(path, &["stash", "list"])?.lines().count(), 1);
        Ok(([read("file"), read("new"), status], undone))
    }

    fn run(directory: &std::path::Path, script: &str) -> Result<()> {
        let output = std::process::Command::new("sh")
            .args(["-ec", script])
            .current_dir(directory)
            .envs(ISOLATED)
            .output()?;
        assert!(output.status.success(), "{script}: {output:?}");
        Ok(())
    }

    #[test]
    fn undoes_a_reset_of_any_kind_keeping_later_changes() -> Result<()> {
        for (mode, change, expected) in [
            ("--soft", "", ["two\n", "two\n", ""]),
            ("--mixed", "", ["two\n", "two\n", ""]),
            ("--hard", "", ["two\n", "two\n", ""]),
            ("--soft", "echo 3 > file", ["3\n", "two\n", " M file\n"]),
            (
                "--soft",
                "echo 3 > file; git add file; echo 4 > file",
                ["4\n", "two\n", "MM file\n"],
            ),
            ("--soft", "echo 3 > new", ["two\n", "3\n", " M new\n"]),
            ("--mixed", "echo 3 > file", ["3\n", "two\n", " M file\n"]),
            ("--mixed", "echo 3 > new", ["two\n", "3\n", " M new\n"]),
            ("--mixed", "git add -N new", ["two\n", "two\n", ""]),
            ("--mixed", "rm new", ["two\n", "two\n", ""]),
            (
                "--soft",
                "git restore --staged --worktree file",
                ["two\n", "two\n", ""],
            ),
            (
                "--hard",
                "git sparse-checkout set --no-cone /new",
                ["", "two\n", ""],
            ),
            (
                "--hard",
                "echo 3 > other; git add other; echo 4 > other",
                ["two\n", "two\n", "AM other\n"],
            ),
        ] {
            let (files, undone) = reset_then(mode, change)?;
            undone.with_context(|| format!("{mode} {change}"))?;
            assert_eq!(files, expected, "{mode} {change}");
        }
        Ok(())
    }

    #[test]
    fn undoes_no_reset_that_later_changes_may_not_be_on_top_of() -> Result<()> {
        for (mode, change, expected) in [
            ("--hard", "echo 3 > file", ["3\n", "", " M file\n"]),
            (
                "--hard",
                "echo 3 > file; echo 3 > new",
                ["3\n", "3\n", " M file\n?? new\n"],
            ),
            (
                "--mixed",
                "echo 3 > file; echo 3 > new",
                ["3\n", "3\n", " M file\n?? new\n"],
            ),
            (
                "--hard",
                "git update-index --assume-unchanged file; echo 3 > file; echo 3 > new; git add new",
                ["3\n", "3\n", "A  new\n"],
            ),
        ] {
            let (files, undone) = reset_then(mode, change)?;
            assert!(undone.is_err(), "{mode} {change}");
            assert_eq!(files, expected, "{mode} {change}");
        }
        Ok(())
    }

    #[test]
    fn undoes_nothing_while_a_rebase_is_under_way() -> Result<()> {
        let (dir, repo) = with_a_stash()?;
        let script = "git commit -q --allow-empty -m two
            git rebase -q --force-rebase --keep-empty --exec false HEAD~1 || true";
        run(dir.path(), script)?;
        let (step, _) = undo(&repo.reflog("HEAD")?).context("nothing to undo")?;
        assert!(repo.take_undo_step(&step, false).is_err());
        assert!(repo.operation().is_some());
        Ok(())
    }

    #[test]
    fn stashes_no_change_that_git_would_lose() -> Result<()> {
        for checks_out in [false, true] {
            let (dir, repo) = with_a_stash()?;
            let path = dir.path();
            run(
                path,
                "echo > hidden; git add .; git commit -qm hidden; git branch other
                git update-index --assume-unchanged hidden; echo mine > hidden; echo > file",
            )?;
            let step = if checks_out {
                Step::Checkout("other".into())
            } else {
                Step::HardReset("HEAD".into())
            };
            assert!(repo.take_undo_step(&step, false).is_err());
            assert_eq!(std::fs::read_to_string(path.join("hidden"))?, "mine\n");
        }
        Ok(())
    }

    #[test]
    fn keeps_what_is_staged_apart() -> Result<()> {
        let (dir, repo) = with_a_stash()?;
        let path = dir.path();
        run(
            path,
            "seq 9 > lines; git add .; git commit -qm lines; (echo a; seq 2 9) > lines
            git add .; (echo a; seq 2 8; echo b) > lines",
        )?;
        repo.take_undo_step(&Step::HardReset("HEAD".into()), false)?;
        assert_eq!(git(path, &["status", "--porcelain"])?, "MM lines\n");
        assert_eq!(git(path, &["stash", "list"])?.lines().count(), 1);
        Ok(())
    }

    #[test]
    fn keeps_in_the_stash_what_was_only_staged_and_no_longer_applies() -> Result<()> {
        for (on_disk, entries) in [("staged", 1), ("changed", 2)] {
            let (dir, repo) = with_a_stash()?;
            let path = dir.path();
            // Too near the line that the undo changes to apply, but not to merge.
            run(
                path,
                &format!(
                    "seq 9 > lines; git add .; git commit -qm lines; git tag to
                    (echo a; seq 2 9) > lines; git commit -qam a
                    (echo a; echo 2; echo staged; seq 4 9) > lines; git add .
                    (echo a; echo 2; echo {on_disk}; seq 4 9) > lines"
                ),
            )?;
            let undone = repo.take_undo_step(&Step::HardReset("to".into()), false);
            assert_eq!(undone.is_err(), entries == 2, "{undone:?}");
            let lines = std::fs::read_to_string(path.join("lines"))?;
            assert_eq!(lines, format!("1\n2\n{on_disk}\n4\n5\n6\n7\n8\n9\n"));
            assert_eq!(git(path, &["stash", "list"])?.lines().count(), entries);
        }
        Ok(())
    }

    #[test]
    fn says_where_changes_are_that_it_could_not_put_back() -> Result<()> {
        let (dir, repo) = with_a_stash()?;
        std::fs::write(dir.path().join("file"), "mine\n")?;
        let failed = repo.with_auto_stash("Auto-stashing changes for undoing to HEAD", || {
            std::fs::write(dir.path().join("file"), "theirs\n")?;
            bail!("no undoing this")
        });
        let error = failed.err().context("it succeeded")?.to_string();
        assert!(error.contains("no undoing this"), "{error}");
        assert!(error.contains("still in the stash"), "{error}");
        assert_eq!(git(dir.path(), &["stash", "list"])?.lines().count(), 2);
        Ok(())
    }

    #[test]
    fn undoes_and_redoes_every_kind_of_pull() -> Result<()> {
        let resolve = "echo resolved > file; git add file; git rebase --continue";
        for (theirs, pull) in [
            ("other", "git pull --no-rebase"),
            ("other", "git pull --rebase"),
            ("other", "git pull --rebase=interactive"),
            ("other", "git pull --rebase origin main"),
            (
                "other",
                "echo dirty > kept; git pull --rebase --autostash; git checkout kept",
            ),
            ("file", &format!("git pull --rebase || ({resolve})")),
        ] {
            let (upstream, _) = with_a_stash()?;
            run(upstream.path(), "echo > kept; git add .; git commit -qm k")?;
            let clone = tempfile::tempdir()?;
            let path = clone.path();
            let url = upstream.path().display().to_string();
            git(path, &["clone", "-q", &url, "."])?;
            let theirs = format!("echo theirs > {theirs}; git add .; git commit -qm theirs");
            run(upstream.path(), &theirs)?;
            run(path, "echo mine > file; git commit -qam mine")?;
            let before = git(path, &["rev-parse", "HEAD"])?;
            let script = format!("export GIT_EDITOR=true GIT_SEQUENCE_EDITOR=true; {pull}");
            run(path, &script)?;
            let after = git(path, &["rev-parse", "HEAD"])?;
            let repo = Repo::open(path)?;
            let (step, _) = undo(&repo.reflog("HEAD")?).context("nothing to undo")?;
            repo.take_undo_step(&step, false)?;
            assert_eq!(git(path, &["rev-parse", "HEAD"])?, before, "{pull}");
            let (step, _) = redo(&repo.reflog("HEAD")?).context("nothing to redo")?;
            repo.take_undo_step(&step, true)?;
            assert_eq!(git(path, &["rev-parse", "HEAD"])?, after, "{pull}");
        }
        Ok(())
    }

    #[test]
    fn undoes_what_brought_in_commits_before_what_was_done_earlier() -> Result<()> {
        for bring in [
            "git cherry-pick other",
            "git merge other",
            "git merge --no-edit --no-ff other",
            "git revert --no-edit HEAD",
            "git cherry-pick other; git branch -m renamed",
        ] {
            let (dir, repo) = with_a_stash()?;
            let path = dir.path();
            run(
                path,
                "git checkout -qb other; echo > new; git add .; git commit -qm new
                git checkout -q main; git commit -q --allow-empty -m two; git reset -q --hard HEAD~",
            )?;
            let before = git(path, &["rev-parse", "HEAD"])?;
            run(path, bring)?;
            let (step, _) = undo(&repo.reflog("HEAD")?).context("nothing to undo")?;
            assert_eq!(step, Step::HardReset(before.trim().into()), "{bring}");
        }
        Ok(())
    }

    /// The reflog newest first, as `(hash, message)`.
    fn reflog(entries: &[(&str, &str)]) -> Vec<ReflogEntry> {
        entries
            .iter()
            .map(|(hash, message)| ReflogEntry {
                hash: (*hash).into(),
                timestamp: 0,
                message: (*message).into(),
                amends: None,
            })
            .collect()
    }

    fn steps(entries: &[(&str, &str)]) -> (Option<Step>, Option<Step>) {
        let reflog = reflog(entries);
        (
            undo(&reflog).map(|(step, _)| step),
            redo(&reflog).map(|(step, _)| step),
        )
    }

    #[test]
    fn undoes_a_commit_with_a_soft_reset_and_has_nothing_to_redo() {
        assert_eq!(
            steps(&[("c2", "commit: two"), ("c1", "commit (initial): one")]),
            (Some(Step::SoftReset("c1".into())), None)
        );
    }

    #[test]
    fn undoes_a_pull_with_a_hard_reset_and_a_reset_by_its_mode() {
        let c2 = || "c2".to_owned();
        for (message, step) in [
            ("reset: moving to HEAD~1", Step::ResetBack(c2())),
            ("pull: Fast-forward", Step::HardReset(c2())),
        ] {
            assert_eq!(
                steps(&[("c1", message), ("c2", "commit: two")]),
                (Some(step), None),
                "{message}"
            );
        }
    }

    #[test]
    fn undoes_a_checkout_by_checking_out_where_it_came_from() {
        assert_eq!(
            steps(&[
                ("c1", "checkout: moving from main to topic"),
                ("c1", "commit (initial): one")
            ]),
            (Some(Step::Checkout("main".into())), None)
        );
    }

    #[test]
    fn steps_past_what_was_undone_and_redoes_it() {
        let entries = [
            ("c1", "[lazygit undo]: updating HEAD"),
            ("c2", "commit: two"),
            ("c1", "commit (initial): one"),
        ];
        assert_eq!(
            steps(&entries),
            (None, Some(Step::ResetBack("c2".into()))),
            "the only commit after the first was undone"
        );
        let redone = [
            ("c2", "[lazygit redo]: updating HEAD"),
            ("c1", "[lazygit undo]: updating HEAD"),
            ("c2", "commit: two"),
            ("c1", "commit (initial): one"),
        ];
        assert_eq!(
            steps(&redone),
            (Some(Step::SoftReset("c1".into())), None),
            "redone, it can be undone again"
        );
    }

    #[test]
    fn undoes_a_whole_rebase() {
        let rebased = [
            ("r2", "rebase (finish): returning to refs/heads/topic"),
            ("r2", "rebase (pick): two"),
            ("base", "rebase (start): checkout main"),
            ("c2", "commit: two"),
        ];
        assert_eq!(
            undo(&reflog(&rebased)).map(|(step, _)| step),
            Some(Step::HardReset("c2".into()))
        );
        let detached = [
            ("r1", "rebase (pick): fix (finish): one"),
            ("base", "rebase (start): checkout main"),
            ("c2", "commit: two"),
        ];
        assert_eq!(steps(&detached), (Some(Step::HardReset("c2".into())), None));
        assert_eq!(
            steps(&detached[1..]),
            (Some(Step::HardReset("c2".into())), None),
            "with nothing to pick"
        );
        let unchanged = [
            ("c2", "rebase: fast-forward"),
            ("c1", "rebase: fast-forward"),
            ("base", "rebase (start): checkout main"),
            ("c2", "commit: two"),
            ("c1", "commit: one"),
        ];
        assert_eq!(steps(&unchanged).0, Some(Step::SoftReset("c1".into())));
        assert_eq!(
            steps(&[
                ("c2", "pull --rebase origin main: Fast-forward"),
                ("c1", "commit: one"),
            ])
            .0,
            Some(Step::HardReset("c1".into())),
            "no rebase"
        );
    }
}

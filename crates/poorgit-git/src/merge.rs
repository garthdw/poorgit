//! Merging a branch into the checked-out one, as lazygit's merge menu does.

use anyhow::{Context as _, Result};
use gix::ObjectId;
use gix::bstr::ByteSlice as _;

use crate::commit_files::Written;
use crate::{DiscardLoss, GitCommand, LockRecovery, Reconcile, Repo};

/// How a merge goes, as lazygit's `MergeVariant`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MergeVariant {
    /// As git and `git.merging.args` decide.
    Regular,
    FastForward,
    NonFastForward,
    /// The branch's changes, staged as one, with no merge commit.
    Squash,
}

/// Whether merges should fast-forward, as `git.merging.args` and then `merge.ff` prefer, as
/// lazygit's `fastForwardMergeUserPreference`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FastForwardPreference {
    FastForward,
    NonFastForward,
    Either,
}

impl Repo {
    /// `git merge` of `branch` into the checked-out branch, with `args` from `git.merging.args`,
    /// as lazygit's `Merge`.
    pub fn merge_command(
        &self,
        branch: &str,
        variant: MergeVariant,
        args: &str,
    ) -> Result<GitCommand> {
        // Git takes a tag of the same name for the branch, and puts the name it is given in the
        // message.
        let (full_name, _) = self.find_branch(branch)?;
        let name = self.git_stdout(&["rev-parse", "--abbrev-ref=strict", &full_name])?;
        let name = String::from_utf8(name)?;
        let variant_args: &[&str] = match variant {
            MergeVariant::Regular => &[],
            MergeVariant::FastForward => &["--ff"],
            MergeVariant::NonFastForward => &["--no-ff"],
            MergeVariant::Squash => &["--squash", "--ff"],
        };
        let mut command = GitCommand::new(
            &self.workdir,
            ["merge", "--no-edit"]
                .into_iter()
                .chain(args.split_whitespace())
                .chain(variant_args.iter().copied())
                .chain(self.without_losing_staged()?)
                .chain([name.trim_end()]),
        );
        command.env.extend(crate::rebase::english_without_editor());
        Ok(command)
    }

    /// `git cherry-pick` of `hashes`, oldest first, keeping those that change nothing, and taking
    /// a merge's changes against its first parent, as lazygit's `CherryPickCommits`.
    pub fn cherry_pick_command(&self, hashes: &[String]) -> Result<GitCommand> {
        let mut args = vec!["cherry-pick", "--allow-empty", "--keep-redundant-commits"];
        if self.has_merge(hashes)? {
            args.push("-m1");
        }
        Ok(self.picking_command(args, hashes))
    }

    /// `git revert` of `hashes`, newest first, a merge against its first parent, with the message
    /// git suggests, as lazygit's `Revert`.
    pub fn revert_command(&self, hashes: &[String]) -> Result<GitCommand> {
        let mut args = vec!["revert"];
        if self.has_merge(hashes)? {
            args.extend(["-m", "1"]);
        }
        Ok(self.picking_command(args, hashes))
    }

    fn has_merge(&self, hashes: &[String]) -> Result<bool> {
        for hash in hashes {
            if self.find_commit(hash)?.parent_ids().count() > 1 {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// `args` then `hashes`, run in English with no editor, so that conflicts are recognised and
    /// the messages git suggests kept.
    fn picking_command(&self, args: Vec<&str>, hashes: &[String]) -> GitCommand {
        let args = args.into_iter().chain(hashes.iter().map(String::as_str));
        let mut command = GitCommand::new(&self.workdir, args);
        command.env.extend(crate::rebase::english_without_editor());
        // Git doesn't use `.git/sequencer` for one commit, and a lock stops it before it changes
        // anything, or after staging its changes, which a retry refuses over.
        if hashes.len() > 1 {
            command.on_lock_error = LockRecovery::AbortSequence {
                git_dir: self.repo.git_dir().to_owned(),
            };
        }
        command
    }

    /// What merging `branch` into the checked-out branch, squashed or not, would lose for good of
    /// the ignored files in its way, which git overwrites.
    pub fn merge_losses(&self, branch: &str) -> Result<Vec<DiscardLoss>> {
        let (_, tip) = self.find_branch(branch)?;
        self.losses_merging(tip)
    }

    fn losses_merging(&self, tip: ObjectId) -> Result<Vec<DiscardLoss>> {
        let head = self.head_id()?;
        let bases = match head {
            Some(head) => self.repo.merge_bases_many(head, &[tip])?,
            None => Vec::new(),
        };
        let mut bases: Vec<String> = bases.iter().map(ToString::to_string).collect();
        let has_diverged = head.is_some_and(|head| !bases.contains(&head.to_string()));
        if bases.is_empty() {
            bases.push(self.empty_tree());
        }
        let tip = tip.to_string();
        let elsewhere = if has_diverged {
            self.written_elsewhere(&tip)?
        } else {
            Vec::new()
        };
        let changes = bases.into_iter().map(|base| (base, tip.clone()));
        self.losses_applying_to(changes, elsewhere)
    }

    /// The files that merging `tip` writes where it doesn't have them, as `HEAD` renamed their
    /// directory. None where git can't merge without a working tree, as before 2.38, or for
    /// unrelated histories.
    fn written_elsewhere(&self, tip: &str) -> Result<Vec<Written>> {
        let args = ["merge-tree", "--write-tree", "--no-messages", "HEAD", tip];
        let merged = self.git(&args)?;
        // git exits with 1 for conflicts, having written the tree with them.
        if !matches!(merged.status.code(), Some(0 | 1)) {
            return Ok(Vec::new());
        }
        match merged.stdout.lines().next() {
            Some(tree) => self.deleted_between(tree.to_str()?, "HEAD"),
            None => Ok(Vec::new()),
        }
    }

    /// What pulling what `fetch_to_pull_command` has fetched into `branch`, the checked-out one,
    /// would lose for good of the ignored files in the way. Nothing where git would first ask how
    /// to reconcile the two.
    pub fn pull_losses(
        &self,
        branch: &str,
        reconcile: Option<Reconcile>,
    ) -> Result<Vec<DiscardLoss>> {
        let mut losses = Vec::new();
        for tip in self.fetched_to_merge()? {
            let is_ahead = match self.head_id()? {
                Some(head) if self.repo.is_ancestor(tip, head)? => continue,
                Some(head) => self.repo.is_ancestor(head, tip)?,
                None => true,
            };
            losses.extend(
                match reconcile.or_else(|| self.configured_reconcile(branch)) {
                    _ if is_ahead => self.losses_merging(tip)?,
                    Some(Reconcile::Merge) => self.losses_merging(tip)?,
                    Some(Reconcile::Rebase) => self.losses_rebasing(&tip.to_string())?,
                    None => Vec::new(),
                },
            );
        }
        Ok(losses)
    }

    /// The commits that the last fetch left for a pull to merge.
    fn fetched_to_merge(&self) -> Result<Vec<ObjectId>> {
        let path = self.repo.git_dir().join("FETCH_HEAD");
        let fetched =
            std::fs::read(&path).with_context(|| format!("couldn't read {}", path.display()))?;
        fetched
            .lines()
            .filter_map(|line| line.split_once_str("\t"))
            .filter(|(_, rest)| !rest.starts_with(b"not-for-merge"))
            .map(|(id, _)| Ok(ObjectId::from_hex(id)?))
            .collect()
    }

    /// How git's config says to pull into `branch` once it has diverged, if it does.
    fn configured_reconcile(&self, branch: &str) -> Option<Reconcile> {
        let config = self.repo.config_snapshot();
        let branch_rebase = format!("branch.{branch}.rebase");
        [branch_rebase.as_str(), "pull.rebase"]
            .into_iter()
            .find_map(|key| config.string(key))
            .map(|value| match value.as_slice() {
                b"false" | b"no" | b"off" | b"0" => Reconcile::Merge,
                _ => Reconcile::Rebase,
            })
            .or_else(|| config.string("pull.ff").map(|_| Reconcile::Merge))
    }

    /// What cherry-picking `hashes` would lose for good, as `merge_losses`.
    pub fn cherry_pick_losses(&self, hashes: &[String]) -> Result<Vec<DiscardLoss>> {
        self.losses_replaying(hashes, false)
    }

    /// What reverting `hashes` would lose for good, as `merge_losses`.
    pub fn revert_losses(&self, hashes: &[String]) -> Result<Vec<DiscardLoss>> {
        self.losses_replaying(hashes, true)
    }

    /// What applying stash entry `index` would lose for good, as `merge_losses`. git refuses to
    /// put back untracked files over others.
    pub fn stash_losses(&self, index: usize) -> Result<Vec<DiscardLoss>> {
        let entry = crate::stash_ref(index);
        self.losses_applying([(format!("{entry}^1"), entry)])
    }

    /// The tree with no files, which a root commit's changes are from.
    pub fn empty_tree(&self) -> String {
        self.repo.object_hash().empty_tree().to_string()
    }

    /// The commit checked out, or the empty tree if there are no commits yet.
    pub fn head_or_empty_tree(&self) -> Result<String> {
        let head = self.head_id()?;
        Ok(head.map_or_else(|| self.empty_tree(), |id| id.to_string()))
    }

    /// Gives the squash merge under way `message`, which `git commit` takes from `SQUASH_MSG`.
    /// A merge that failed without writing it didn't start, and is left so.
    pub fn set_squash_message(&self, message: &str) -> Result<()> {
        let path = self.repo.git_dir().join("SQUASH_MSG");
        if path.exists() {
            std::fs::write(&path, format!("{message}\n"))
                .with_context(|| format!("couldn't write {}", path.display()))?;
        }
        Ok(())
    }

    /// Whether merges should fast-forward, as `args`, `git.merging.args`, then `merge.ff` say.
    pub fn fast_forward_preference(&self, args: &str) -> FastForwardPreference {
        // `--ff-only` is a `--ff` too.
        if args.contains("--ff") {
            return FastForwardPreference::FastForward;
        }
        if args.contains("--no-ff") {
            return FastForwardPreference::NonFastForward;
        }
        let configured = self
            .repo
            .config_snapshot()
            .string("merge.ff")
            .map(|value| value.to_str_lossy().into_owned());
        match configured.as_deref() {
            Some("true" | "only") => FastForwardPreference::FastForward,
            Some("false") => FastForwardPreference::NonFastForward,
            _ => FastForwardPreference::Either,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{ISOLATED, git};
    use crate::{Diverged, Operation, OperationStep, Ran};
    use pretty_assertions::assert_eq;

    fn run(repo: &Repo, mut command: GitCommand) -> Result<Ran> {
        command
            .env
            .extend(ISOLATED.map(|(name, value)| (name.to_owned(), value.to_owned())));
        repo.run_to_conflicts(command)
    }

    /// A repository on `main` with `file` committed, and branch `topic` changing it to `topic`;
    /// `main` changes it to `main` too if `diverged`.
    fn with_topic(diverged: bool) -> Result<(tempfile::TempDir, Repo)> {
        let dir = tempfile::tempdir()?;
        let path = dir.path();
        git(path, &["init", "-q", "-b", "main"])?;
        std::fs::write(path.join("file"), "base\n")?;
        git(path, &["add", "file"])?;
        git(path, &["commit", "-q", "-m", "base"])?;
        git(path, &["checkout", "-q", "-b", "topic"])?;
        std::fs::write(path.join("file"), "topic\n")?;
        git(path, &["commit", "-q", "-am", "topic"])?;
        git(path, &["checkout", "-q", "main"])?;
        if diverged {
            std::fs::write(path.join("file"), "main\n")?;
            git(path, &["commit", "-q", "-am", "main"])?;
        }
        let repo = Repo::open(path)?;
        Ok((dir, repo))
    }

    #[test]
    fn says_whether_merges_fast_forward() -> Result<()> {
        let (dir, repo) = with_topic(false)?;
        assert!(repo.can_fast_forward_to("topic")?);
        assert_eq!(
            repo.fast_forward_preference(""),
            FastForwardPreference::Either
        );
        assert_eq!(
            repo.fast_forward_preference("--ff-only"),
            FastForwardPreference::FastForward
        );
        assert_eq!(
            repo.fast_forward_preference("--no-ff"),
            FastForwardPreference::NonFastForward
        );
        git(dir.path(), &["config", "merge.ff", "false"])?;
        let repo = Repo::open(dir.path())?;
        assert_eq!(
            repo.fast_forward_preference(""),
            FastForwardPreference::NonFastForward
        );
        git(dir.path(), &["checkout", "-q", "--orphan", "unborn"])?;
        assert!(Repo::open(dir.path())?.can_fast_forward_to("topic")?);
        let (_dir, diverged) = with_topic(true)?;
        assert!(!diverged.can_fast_forward_to("topic")?);
        Ok(())
    }

    #[test]
    fn merges_a_branch_rather_than_a_tag_of_its_name() -> Result<()> {
        let (dir, repo) = with_topic(true)?;
        git(dir.path(), &["tag", "topic", "main~1"])?;
        git(dir.path(), &["reset", "-q", "--hard", "main~1"])?;
        let merge = repo.merge_command("topic", MergeVariant::NonFastForward, "")?;
        assert_eq!(run(&repo, merge)?, Ran::Done);
        assert_eq!(std::fs::read_to_string(dir.path().join("file"))?, "topic\n");
        Ok(())
    }

    /// `with_topic` with another file, `other`, and git set to stash changes itself.
    fn autostashing() -> Result<(tempfile::TempDir, Repo)> {
        let (dir, repo) = with_topic(false)?;
        let path = dir.path();
        std::fs::write(path.join("other"), "base\n")?;
        git(path, &["add", "other"])?;
        git(path, &["commit", "-q", "-m", "other"])?;
        for name in ["merge.autoStash", "rebase.autoStash"] {
            git(path, &["config", name, "true"])?;
        }
        Ok((dir, repo))
    }

    #[test]
    fn loses_no_staged_changes_where_git_stashes_them_itself() -> Result<()> {
        let (dir, repo) = autostashing()?;
        let path = dir.path();
        std::fs::write(path.join("other"), "staged\n")?;
        git(path, &["add", "other"])?;
        std::fs::write(path.join("other"), "changed since\n")?;
        let merge = || repo.merge_command("topic", MergeVariant::Regular, "");
        // git refuses to merge over them.
        assert!(run(&repo, merge()?).is_err());
        assert_eq!(git(path, &["show", ":other"])?, "staged\n");

        std::fs::write(path.join("other"), "staged\nand more\n")?;
        assert_eq!(run(&repo, merge()?)?, Ran::Done, "nothing is lost");
        Ok(())
    }

    #[test]
    fn keeps_what_was_only_staged_while_pulling() -> Result<()> {
        for rebases in ["false", "true"] {
            // The last conflicts, which has git keep it all in the stash itself.
            for (name, on_disk, entries, is_lost) in [
                ("other", "changed since\n", 1, true),
                ("other", "staged\nand more\n", 0, false),
                ("file", "changed since\n", 1, false),
            ] {
                let (dir, repo) = autostashing()?;
                let path = dir.path();
                git(path, &["branch", "-q", "--set-upstream-to=topic"])?;
                git(path, &["config", "pull.rebase", rebases])?;
                let mut pull = repo.pull_command(None, None);
                pull.env
                    .extend(ISOLATED.map(|(name, value)| (name.to_owned(), value.to_owned())));
                // While it asks for credentials, say.
                std::fs::write(path.join(name), "staged\n")?;
                git(path, &["add", name])?;
                std::fs::write(path.join(name), on_disk)?;
                let pulled = repo.pulled(pull.run_with_credentials(|_| None));
                assert_eq!(pulled.is_err(), is_lost, "{pulled:?}");
                git(path, &["merge-base", "--is-ancestor", "topic", "HEAD"])?;
                if name == "other" {
                    assert_eq!(std::fs::read_to_string(path.join(name))?, on_disk);
                }
                assert_eq!(git(path, &["stash", "list"])?.lines().count(), entries);
                if entries == 1 {
                    let staged = format!("stash@{{0}}^2:{name}");
                    assert_eq!(git(path, &["show", &staged])?, "staged\n");
                }
            }
        }
        Ok(())
    }

    #[test]
    fn says_what_a_merge_overwrites_in_a_renamed_directory() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path();
        git(path, &["init", "-q", "-b", "main"])?;
        std::fs::create_dir(path.join("old"))?;
        for file in ["a", "b", "c"] {
            std::fs::write(path.join("old").join(file), format!("{file}\n").repeat(9))?;
        }
        git(path, &["add", "."])?;
        git(path, &["commit", "-q", "-m", "base"])?;
        git(path, &["checkout", "-q", "-b", "topic"])?;
        std::fs::write(path.join("old/conf"), "theirs\n")?;
        git(path, &["add", "."])?;
        git(path, &["commit", "-q", "-m", "conf"])?;
        git(path, &["checkout", "-q", "main"])?;
        git(path, &["mv", "old", "new"])?;
        git(path, &["commit", "-q", "-m", "rename"])?;
        git(path, &["config", "merge.directoryRenames", "true"])?;
        std::fs::write(path.join(".git/info/exclude"), "conf\n")?;
        std::fs::write(path.join("new/conf"), "mine\n")?;
        let repo = Repo::open(path)?;
        assert_eq!(
            repo.merge_losses("topic")?,
            [DiscardLoss::Ignored(vec!["new/conf".into()])]
        );
        Ok(())
    }

    /// `main`, with `kept`, and what only it deleted, `dropped`, and `edited`, which `topic` did
    /// edit, each ignored since; and `topic`, which added `new` and `dir/new`.
    fn with_ignored_files() -> Result<(tempfile::TempDir, Repo)> {
        let dir = tempfile::tempdir()?;
        let path = dir.path();
        let write = |files: &[&str], contents: &str| -> Result<()> {
            for file in files {
                std::fs::write(path.join(file), contents)?;
            }
            Ok(())
        };
        git(path, &["init", "-q", "-b", "main"])?;
        write(&["kept", "dropped", "edited"], "base\n")?;
        git(path, &["add", "."])?;
        git(path, &["commit", "-q", "-m", "base"])?;
        git(path, &["checkout", "-q", "-b", "topic"])?;
        std::fs::create_dir(path.join("dir"))?;
        write(&["kept", "edited", "new", "dir/new"], "topic\n")?;
        git(path, &["add", "."])?;
        git(path, &["commit", "-q", "-m", "topic"])?;
        git(path, &["checkout", "-q", "main"])?;
        git(path, &["rm", "-q", "dropped", "edited"])?;
        git(path, &["commit", "-q", "-m", "drop"])?;
        std::fs::write(path.join(".git/info/exclude"), "/*\n")?;
        write(&["dropped", "edited", "new", "dir", "other"], "mine\n")?;
        let repo = Repo::open(path)?;
        Ok((dir, repo))
    }

    fn ignored(paths: &[&str]) -> Vec<DiscardLoss> {
        vec![DiscardLoss::Ignored(
            paths.iter().map(|path| (*path).to_owned()).collect(),
        )]
    }

    #[test]
    fn finds_the_ignored_files_a_merge_or_pick_would_overwrite() -> Result<()> {
        let hash = |repo: &Repo, of: &str| -> Result<String> {
            Ok(git(repo.workdir(), &["rev-parse", of])?.trim().to_owned())
        };
        let overwritten = ["dir", "edited", "new"];
        let (_dir, repo) = with_ignored_files()?;
        assert_eq!(repo.merge_losses("topic")?, ignored(&overwritten));
        let picked = [hash(&repo, "topic")?];
        assert_eq!(repo.cherry_pick_losses(&picked)?, ignored(&overwritten));
        let reverted = [hash(&repo, "main")?];
        assert_eq!(
            repo.revert_losses(&reverted)?,
            ignored(&["dropped", "edited"])
        );
        let root = [hash(&repo, "main~")?];
        assert_eq!(
            repo.cherry_pick_losses(&root)?,
            ignored(&["dropped", "edited"])
        );

        // Those are what git overwrites: it stops for `edited`, deleted here and changed there.
        let command = repo.merge_command("topic", MergeVariant::Regular, "")?;
        run(&repo, command)?;
        let contents = |path: &str| std::fs::read_to_string(repo.workdir().join(path));
        for path in ["edited", "new", "dir/new"] {
            assert_eq!(contents(path)?, "topic\n", "{path}");
        }
        for path in ["dropped", "other"] {
            assert_eq!(contents(path)?, "mine\n", "{path}");
        }

        let (_dir, repo) = with_ignored_files()?;
        git(repo.workdir(), &["checkout", "-q", "--orphan", "unrelated"])?;
        git(repo.workdir(), &["rm", "-q", "--cached", "kept"])?;
        let repo = Repo::open(repo.workdir())?;
        assert_eq!(
            repo.merge_losses("topic")?,
            ignored(&["dir", "dropped", "edited", "kept", "new"]),
            "with no commits in common, all of them"
        );
        Ok(())
    }

    #[test]
    fn finds_the_ignored_files_a_stash_entry_would_overwrite() -> Result<()> {
        let (_dir, repo) = with_ignored_files()?;
        let path = repo.workdir();
        git(path, &["add", "--force", "new"])?;
        std::fs::write(path.join("kept"), "stashed\n")?;
        git(path, &["stash", "push", "-q"])?;
        git(path, &["commit", "-q", "--allow-empty", "-m", "later"])?;
        assert_eq!(repo.stash_losses(0)?, [], "nothing in the way");
        std::fs::write(path.join("new"), "since\n")?;
        assert_eq!(repo.stash_losses(0)?, ignored(&["new"]));
        repo.stash_pop(0)?;
        assert_eq!(std::fs::read_to_string(path.join("new"))?, "mine\n");
        Ok(())
    }

    #[test]
    fn asks_how_to_pull_a_diverged_branch_then_does_so() -> Result<()> {
        for (reconcile, merges) in [(Reconcile::Merge, "1\n"), (Reconcile::Rebase, "0\n")] {
            let (dir, repo) = with_topic(false)?;
            let path = dir.path();
            std::fs::write(path.join("other"), "main\n")?;
            git(path, &["add", "other"])?;
            git(path, &["commit", "-q", "-m", "main"])?;
            git(path, &["branch", "-q", "--set-upstream-to=topic"])?;
            let pull = |reconcile| {
                let mut pull = repo.pull_command(None, reconcile);
                pull.env
                    .extend(ISOLATED.map(|(name, value)| (name.to_owned(), value.to_owned())));
                repo.pulled(pull.run_with_credentials(|_| None))
            };
            let refused = pull(None).err().context("pulled without being told how")?;
            assert!(refused.is::<Diverged>(), "{refused:#}");
            pull(Some(reconcile))?;
            git(path, &["merge-base", "--is-ancestor", "topic", "HEAD"])?;
            assert_eq!(
                git(path, &["rev-list", "--count", "--merges", "HEAD"])?,
                merges
            );
        }
        Ok(())
    }

    #[test]
    fn squash_merges_with_the_message_given_and_commits_it() -> Result<()> {
        let (dir, repo) = with_topic(false)?;
        let merge = repo.merge_command("topic", MergeVariant::Squash, "")?;
        assert_eq!(run(&repo, merge)?, Ran::Done);
        repo.set_squash_message("Squash merge topic into main")?;
        assert_eq!(repo.operation(), Some(Operation::SquashMerge));
        let commit = repo.operation_command(Operation::SquashMerge, OperationStep::Continue);
        run(&repo, commit)?;
        assert_eq!(repo.operation(), None);
        assert_eq!(
            git(dir.path(), &["log", "--format=%s", "-1"])?,
            "Squash merge topic into main\n"
        );
        assert_eq!(std::fs::read_to_string(dir.path().join("file"))?, "topic\n");
        Ok(())
    }

    #[test]
    fn cherry_picks_commits_oldest_first_keeping_empty_ones() -> Result<()> {
        let (dir, repo) = with_topic(false)?;
        git(dir.path(), &["checkout", "-q", "-b", "two", "topic"])?;
        std::fs::write(dir.path().join("second"), "second\n")?;
        git(dir.path(), &["add", "second"])?;
        git(dir.path(), &["commit", "-q", "-m", "second"])?;
        git(
            dir.path(),
            &["commit", "-q", "--allow-empty", "-m", "empty"],
        )?;
        let picked: Vec<String> = git(dir.path(), &["rev-list", "--reverse", "topic..two"])?
            .lines()
            .map(str::to_owned)
            .collect();
        git(dir.path(), &["checkout", "-q", "main"])?;
        assert_eq!(run(&repo, repo.cherry_pick_command(&picked)?)?, Ran::Done);
        assert_eq!(
            git(dir.path(), &["log", "--format=%s", "-2"])?,
            "empty\nsecond\n"
        );
        Ok(())
    }

    #[test]
    fn reverts_commits_newest_first() -> Result<()> {
        let (dir, repo) = with_topic(false)?;
        git(dir.path(), &["merge", "-q", "--ff-only", "topic"])?;
        std::fs::write(dir.path().join("file"), "again\n")?;
        git(dir.path(), &["commit", "-q", "-am", "again"])?;
        let reverted: Vec<String> = git(dir.path(), &["rev-list", "-2", "HEAD"])?
            .lines()
            .map(str::to_owned)
            .collect();
        assert_eq!(run(&repo, repo.revert_command(&reverted)?)?, Ran::Done);
        assert_eq!(std::fs::read_to_string(dir.path().join("file"))?, "base\n");
        assert_eq!(
            git(dir.path(), &["log", "--format=%s", "-2"])?,
            "Revert \"topic\"\nRevert \"again\"\n"
        );
        Ok(())
    }

    #[test]
    fn aborts_a_merge_once_changes_made_since_it_stopped_are_discarded() -> Result<()> {
        let (dir, repo) = with_topic(true)?;
        let merge = repo.merge_command("topic", MergeVariant::Regular, "")?;
        assert_eq!(run(&repo, merge)?, Ran::Conflicts);
        std::fs::write(dir.path().join("file"), "resolved\n")?;
        git(dir.path(), &["add", "file"])?;
        std::fs::write(dir.path().join("file"), "resolved, then changed\n")?;
        let abort = || repo.operation_command(Operation::Merge, OperationStep::Abort);
        assert!(run(&repo, abort()).is_err(), "git won't abort over them");
        let plan = repo.plan_discard(crate::Discards::Unstaged, &repo.status(50)?, &[])?;
        repo.carry_out(&plan)?;
        run(&repo, abort())?;
        assert_eq!(repo.operation(), None);
        assert_eq!(std::fs::read_to_string(dir.path().join("file"))?, "main\n");
        Ok(())
    }

    #[test]
    fn aborts_a_squash_merge_that_conflicts() -> Result<()> {
        let (dir, repo) = with_topic(true)?;
        let merge = repo.merge_command("topic", MergeVariant::Squash, "")?;
        assert_eq!(run(&repo, merge)?, Ran::Conflicts);
        assert_eq!(repo.operation(), Some(Operation::SquashMerge));
        let abort = repo.operation_command(Operation::SquashMerge, OperationStep::Abort);
        run(&repo, abort)?;
        assert_eq!(repo.operation(), None);
        assert_eq!(std::fs::read_to_string(dir.path().join("file"))?, "main\n");
        Ok(())
    }
}

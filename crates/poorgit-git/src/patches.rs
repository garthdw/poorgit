//! Applying a custom patch, and the plumbing that moves one between commits, as lazygit's
//! `PatchCommands`.

use anyhow::{Context as _, Result, bail};
use gix::bstr::{BStr, BString, ByteSlice as _};

use std::path::Path;

use crate::command::{ENGLISH, with_temporary_index};
use crate::{
    CommitChanges, DiffOptions, Operation, OperationStep, Ran, Repo, TodoEdit, short_hash,
};

/// A step of moving a custom patch between commits, as lazygit's `PatchCommands` take them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PatchStep {
    /// Stashes the changes to tracked files, if there are any, with this message, for a later
    /// `StashPop`.
    Stash(String),
    /// Pops the stash entry of this commit, which the `Stash` before fills in if it makes one.
    StashPop(Option<String>),
    /// Starts an interactive rebase that stops at `stop`, keeping commits that become empty if
    /// `keep_emptied`.
    Rebase {
        stop: RebaseStop,
        keep_emptied: bool,
    },
    /// Makes the stopped rebase pick, in place of commit `hash`, a copy of it whose parent has
    /// `patch` applied.
    PickCopyWithPatch { hash: String, patch: String },
    /// Applies a patch to the index and working tree, three-way, reversed if `reverse`.
    Apply { patch: PatchText, reverse: bool },
    /// Amends `HEAD` with the index.
    AmendHead,
    Commit {
        summary: String,
        description: String,
    },
    /// Takes the diff from `HEAD` to commit `hash`, for a later `PatchText::Taken`.
    TakeDiffTo(String),
    /// Continues the stopped rebase.
    Continue,
    /// Continues the stopped rebase without the commit it stopped at.
    Skip,
    /// Has `HEAD` be commit `hash`, which the step before continued the rebase to, for the steps
    /// after to change. Where it conflicted, it is first committed `onto` what was `HEAD` then,
    /// even if nothing is left of it: git would go on past it, or drop it.
    ChangeCommit { hash: String, onto: Option<String> },
    /// Has the files at `paths` be as they were before commit `hash`, which the rebase stopped at.
    TakeBack { hash: String, paths: Vec<BString> },
}

impl PatchStep {
    /// The steps that take the changes to the files at `paths` out of commit `hash`, stopped at by
    /// `stop`, as lazygit's `DiscardOldFileChanges`.
    pub fn discarding_files(hash: &str, stop: &RebaseStop, paths: &[BString]) -> Vec<Self> {
        vec![
            Self::Rebase {
                stop: stop.clone(),
                keep_emptied: false,
            },
            Self::TakeBack {
                hash: hash.to_owned(),
                paths: paths.to_vec(),
            },
            Self::AmendHead,
            Self::Continue,
        ]
    }
}

/// Where a rebase stops to change the commits: onto `base`, or from the root, with its todos
/// changed as `edit` says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RebaseStop {
    pub base: Option<String>,
    pub edit: TodoEdit,
}

/// What to do with the custom patch, with the rebase stops worked out from the commits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PatchOp {
    /// Applies it to the index and working tree, reversed if `reverse`, staging `stage` first.
    Apply { reverse: bool, stage: Vec<String> },
    /// Takes it out of its commit, stopped at.
    Remove(RebaseStop),
    /// Takes it out of its commit, stopped at, into the index, stashing any changes to tracked
    /// files around it.
    IntoIndex(RebaseStop),
    /// Takes it out of its commit, stopped at, into a new commit after it.
    NewCommit {
        stop: RebaseStop,
        summary: String,
        description: String,
    },
    /// Takes it out of its commit into a new one before it, stopping at its parent.
    NewCommitBefore {
        stop: RebaseStop,
        summary: String,
        description: String,
    },
    /// Moves it into an older commit, stopped at.
    MoveDown(RebaseStop),
    /// Moves it into a newer commit, `target`, stopping at both.
    MoveUp { stop: RebaseStop, target: String },
}

impl PatchOp {
    /// Where the rebase that does this stops first, if it takes one.
    pub fn stop(&self) -> Option<&RebaseStop> {
        match self {
            PatchOp::Apply { .. } => None,
            PatchOp::Remove(stop)
            | PatchOp::IntoIndex(stop)
            | PatchOp::NewCommit { stop, .. }
            | PatchOp::NewCommitBefore { stop, .. }
            | PatchOp::MoveDown(stop)
            | PatchOp::MoveUp { stop, .. } => Some(stop),
        }
    }

    /// lazygit's `PatchCommands` for this on the patch of commit `hash`, as steps: `forward` is
    /// the patch's text to apply, `reverse` to take it out with.
    pub fn steps(&self, hash: &str, forward: String, reverse: String) -> Vec<PatchStep> {
        let rebase = |stop: &RebaseStop, keep_emptied| PatchStep::Rebase {
            stop: stop.clone(),
            keep_emptied,
        };
        let take_out = |stop: &RebaseStop, keep_emptied| {
            vec![
                rebase(stop, keep_emptied),
                PatchStep::Apply {
                    patch: PatchText::Text(reverse.clone()),
                    reverse: true,
                },
                PatchStep::AmendHead,
            ]
        };
        // Taken out of its commit, the patch is applied again as the diff from `HEAD` to the
        // commit as it was, which a patch of only some of a run of added lines doesn't conflict
        // with itself in.
        let take = PatchStep::TakeDiffTo(hash.to_owned());
        let apply_taken = PatchStep::Apply {
            patch: PatchText::Taken,
            reverse: false,
        };
        // Put into an earlier commit, the rebase picks a copy of the patch's own commit whose
        // parent has the patch in it already.
        let put_before = |stop: &RebaseStop| {
            vec![
                rebase(stop, true),
                PatchStep::PickCopyWithPatch {
                    hash: hash.to_owned(),
                    patch: forward.clone(),
                },
                PatchStep::Apply {
                    patch: PatchText::Text(forward.clone()),
                    reverse: false,
                },
            ]
        };
        let commit = |summary: &String, description: &String| PatchStep::Commit {
            summary: summary.clone(),
            description: description.clone(),
        };
        let mut steps = Vec::new();
        match self {
            PatchOp::Apply { .. } => {}
            PatchOp::Remove(stop) => {
                steps = take_out(stop, false);
                steps.push(PatchStep::Continue);
            }
            PatchOp::IntoIndex(stop) => {
                steps.push(PatchStep::Stash(format!(
                    "Auto-stashing changes for moving custom patch to index from {}",
                    short_hash(hash)
                )));
                steps.extend(take_out(stop, false));
                steps.extend([
                    take,
                    PatchStep::Continue,
                    apply_taken,
                    PatchStep::StashPop(None),
                ]);
            }
            PatchOp::NewCommit {
                stop,
                summary,
                description,
            } => {
                steps = take_out(stop, false);
                steps.extend([
                    take,
                    apply_taken,
                    commit(summary, description),
                    PatchStep::Continue,
                ]);
            }
            PatchOp::NewCommitBefore {
                stop,
                summary,
                description,
            } => {
                steps = put_before(stop);
                steps.extend([commit(summary, description), PatchStep::Continue]);
            }
            PatchOp::MoveDown(stop) => {
                steps = put_before(stop);
                steps.extend([PatchStep::AmendHead, PatchStep::Continue]);
            }
            PatchOp::MoveUp { stop, target } => {
                // The commit to move it into may be left empty until it is there.
                steps = take_out(stop, true);
                steps.extend([
                    take,
                    PatchStep::Continue,
                    PatchStep::ChangeCommit {
                        hash: target.clone(),
                        onto: None,
                    },
                    apply_taken,
                    PatchStep::AmendHead,
                    PatchStep::Continue,
                ]);
            }
        }
        steps
    }
}

/// A patch to apply.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PatchText {
    Text(String),
    /// The diff the last `TakeDiffTo` took.
    Taken,
}

impl Repo {
    /// The diffs of the files at `paths` in commit `hash`, from its first parent or from
    /// nothing for a root commit, as git prints them for patches to be built from. A file the
    /// commit renamed is diffed along with its previous path, so that git diffs it as the rename
    /// the commit's diffs show, whose lines a patch is built from. A path the commit doesn't
    /// change, such as a stash entry's untracked file, is an error.
    pub fn commit_plain_diffs(
        &self,
        hash: &str,
        paths: &[&BStr],
        options: &DiffOptions,
    ) -> Result<Vec<String>> {
        let changes = self.commit_files(hash, options.rename_threshold)?;
        self.plain_diffs_of(&changes, hash, paths, options)
    }

    /// The diffs of the files at `paths` from commit `base`, or from nothing, to commit `hash`, as
    /// `commit_plain_diffs` gives those of one commit.
    pub fn range_plain_diffs(
        &self,
        base: Option<&str>,
        hash: &str,
        paths: &[&BStr],
        options: &DiffOptions,
    ) -> Result<Vec<String>> {
        let changes = self.changes_between(base, hash, options.rename_threshold)?;
        self.plain_diffs_of(&changes, hash, paths, options)
    }

    fn plain_diffs_of(
        &self,
        changes: &CommitChanges,
        hash: &str,
        paths: &[&BStr],
        options: &DiffOptions,
    ) -> Result<Vec<String>> {
        paths
            .iter()
            .map(|&path| {
                let file = changes
                    .files
                    .iter()
                    .find(|file| file.path == path)
                    .with_context(|| {
                        let from = changes
                            .parent
                            .as_deref()
                            .map_or("nothing", crate::short_hash);
                        let to = crate::short_hash(hash);
                        format!("{path} isn't among the files changed from {from} to {to}")
                    })?;
                let paths: Vec<&BStr> = file.paths().collect();
                let mut command = self.commands().commit_diff_command(
                    hash,
                    changes.parent.as_deref(),
                    &paths,
                    &options.plain(),
                )?;
                crate::command::only_files(&mut command, &paths)?;
                let output = command.stdout()?;
                String::from_utf8(output)
                    .context("can't build a patch from a diff that isn't UTF-8")
            })
            .collect()
    }

    /// Applies `patch` to the index and the working tree, three-way so that what doesn't apply
    /// cleanly leaves conflicts, or with `reverse` takes it out of them. In English, to tell
    /// conflicts from a patch that can't be applied.
    pub fn apply_patch(&self, patch: &str, reverse: bool) -> Result<()> {
        let mut args = vec!["apply", "--index", "--3way"];
        if reverse {
            args.push("--reverse");
        }
        args.push("-");
        self.writing(&args).with_env(&ENGLISH).stdout_given(patch)?;
        Ok(())
    }

    /// The diff from `HEAD` to commit `hash`, to apply as a patch.
    pub fn diff_head_to(&self, hash: &str) -> Result<String> {
        let range = format!("HEAD..{hash}");
        let output = self
            .reading([
                "-c",
                "diff.noprefix=false",
                "diff",
                "--no-ext-diff",
                "--no-color",
                range.as_ref(),
            ])
            .stdout()?;
        String::from_utf8(output).context("can't move a patch whose diff isn't UTF-8")
    }

    /// A copy of commit `hash`, of the same tree, author and message, whose parent is its own
    /// parent with `patch` applied, made without touching the index or working tree, as
    /// lazygit's `copyCommitWithPatchInParent`. A rebase picking it rather than the commit
    /// doesn't have to tell that the patch, applied before it, is in it already.
    pub fn copy_commit_with_patch_in_parent(&self, hash: &str, patch: &str) -> Result<String> {
        let parent = self
            .first_parent(hash)?
            .with_context(|| format!("{hash} has no parent to apply the patch to"))?;
        let tree = self.changed_tree(&parent, &["apply", "--cached", "-"], patch)?;
        let object = self.reading(["cat-file", "commit", hash]).stdout()?;
        let object = object.to_str_lossy();
        let parent = self.write_commit(&with_header(&object, "tree", &tree))?;
        self.write_commit(&with_header(&object, "parent", &parent))
    }

    /// The tree that commit `from` would have once git with `args`, given `input`, has changed the
    /// index, made without touching the repository's own.
    pub(crate) fn changed_tree(&self, from: &str, args: &[&str], input: &str) -> Result<String> {
        with_temporary_index(|env| {
            self.reading(["read-tree", from]).with_env(env).stdout()?;
            self.writing(args).with_env(env).stdout_given(input)?;
            let tree = self.writing(["write-tree"]).with_env(env).stdout()?;
            Ok(tree.to_str_lossy().trim().to_owned())
        })
    }

    /// Runs `steps`, with what `editor` finds as the sequence editor of a rebase they start,
    /// leaving in it those still to run: none once all have, or if one stops for conflicts, the steps for once
    /// they are resolved, which begin by continuing the rebase where git stopped it. A step that
    /// fails is left to run again, unless the steps start the rebase themselves: that is aborted,
    /// as lazygit does, leaving the commits as they were, and no steps are left.
    pub fn run_patch_steps<'editor>(
        &self,
        editor: impl Fn() -> Result<&'editor Path>,
        steps: &mut Vec<PatchStep>,
    ) -> Result<Ran> {
        let starts = steps
            .iter()
            .any(|step| matches!(step, PatchStep::Rebase { .. }));
        let mut started = false;
        while let Some((step, later)) = steps.split_first_mut() {
            let rebases = matches!(step, PatchStep::Rebase { .. });
            match self.run_patch_step(&editor, step, later) {
                Ok(Ran::Done) => {
                    steps.remove(0);
                }
                Ok(Ran::Conflicts) => {
                    // A rebase stopped for conflicts goes on with `--continue` once they are
                    // resolved, unless in the commit to change; a patch applied with conflicts,
                    // with the steps after it.
                    if let Some(PatchStep::ChangeCommit { hash, onto }) = later.first_mut()
                        && self.rebase_reached(hash)
                    {
                        *onto = Some(self.head_hash()?);
                        steps.remove(0);
                    } else if rebases || matches!(step, PatchStep::Continue | PatchStep::Skip) {
                        *step = PatchStep::Continue;
                    } else {
                        steps.remove(0);
                    }
                    return Ok(Ran::Conflicts);
                }
                Err(error) => {
                    if *step == PatchStep::Skip {
                        *step = PatchStep::Continue;
                    }
                    if starts {
                        steps.clear();
                    }
                    if started && self.operation() == Some(Operation::Rebase) {
                        self.operation_command(Operation::Rebase, OperationStep::Abort)
                            .run()
                            .context("couldn't abort the rebase after a step failed")?;
                    }
                    return Err(error);
                }
            }
            started |= rebases;
        }
        Ok(Ran::Done)
    }

    /// Runs `step`, filling in what it takes for the steps `later`.
    fn run_patch_step<'editor>(
        &self,
        editor: impl Fn() -> Result<&'editor Path>,
        step: &PatchStep,
        later: &mut [PatchStep],
    ) -> Result<Ran> {
        match step {
            PatchStep::Stash(message) => {
                if self.working_tree().has_changes_to_tracked_files()? {
                    self.stash().push_tracked(message)?;
                    let stashed = self.ref_id("refs/stash")?;
                    for step in later {
                        if let PatchStep::StashPop(entry) = step {
                            *entry = Some(stashed.clone());
                        }
                    }
                }
            }
            PatchStep::StashPop(None) => {}
            PatchStep::StashPop(Some(entry)) => self.stash().pop(self.stash().index_of(entry)?)?,
            PatchStep::Rebase {
                stop: RebaseStop { base, edit },
                keep_emptied,
            } => {
                let editor = editor()?;
                let command = if *keep_emptied {
                    self.rebase_keeping_emptied_command(editor, base.as_deref(), edit)?
                } else {
                    self.rebase_command(editor, base.as_deref(), edit)?
                };
                return self.run_to_conflicts(command);
            }
            PatchStep::PickCopyWithPatch { hash, patch } => {
                let copy = self.copy_commit_with_patch_in_parent(hash, patch)?;
                self.replace_rebase_todo_commit(hash, &copy)?;
            }
            PatchStep::Apply { patch, reverse } => {
                let patch = match patch {
                    PatchText::Text(patch) => patch.as_str(),
                    PatchText::Taken => bail!("no diff was taken to apply"),
                };
                if let Err(error) = self.apply_patch(patch, *reverse) {
                    if format!("{error:#}").contains("with conflicts") {
                        return Ok(Ran::Conflicts);
                    }
                    return Err(error);
                }
            }
            PatchStep::AmendHead => self.amend_command().run()?,
            PatchStep::Commit {
                summary,
                description,
            } => self.commit_command(summary, description, false).run()?,
            PatchStep::TakeDiffTo(hash) => {
                let diff = self.diff_head_to(hash)?;
                for step in later {
                    if let PatchStep::Apply { patch, .. } = step
                        && *patch == PatchText::Taken
                    {
                        *patch = PatchText::Text(diff.clone());
                    }
                }
            }
            PatchStep::Continue | PatchStep::Skip => {
                let go_on = match step {
                    PatchStep::Skip => OperationStep::Skip,
                    _ => OperationStep::Continue,
                };
                if let Some(PatchStep::ChangeCommit { hash, .. }) = later.first() {
                    return self.go_on_to_edit(go_on, hash);
                }
                return match go_on {
                    OperationStep::Continue => self.continue_rebase(),
                    _ => self.run_to_conflicts(self.operation_command(Operation::Rebase, go_on)),
                };
            }
            PatchStep::TakeBack { hash, paths } => self.take_back(hash, paths)?,
            PatchStep::ChangeCommit { hash, onto } => {
                if !self.rebase_reached(hash) {
                    bail!("the rebase isn't at the commit the patch is being moved into");
                }
                if *onto == Some(self.head_hash()?) {
                    // As a rebase commits, without the hooks that could refuse it.
                    self.run_git(&[
                        "commit",
                        "--no-verify",
                        "--allow-empty",
                        "--allow-empty-message",
                        "-C",
                        hash,
                    ])?;
                }
            }
        }
        Ok(Ran::Done)
    }

    /// Writes `object`, a commit as `git cat-file` prints it, giving its hash.
    fn write_commit(&self, object: &str) -> Result<String> {
        let hash = self
            .writing(["hash-object", "-t", "commit", "-w", "--stdin"])
            .stdout_given(object)?;
        Ok(hash.to_str_lossy().trim().to_owned())
    }
}

/// `object`, a commit as `git cat-file` prints it, with header `name` set to `value`, and its
/// signature dropped since it no longer matches.
fn with_header(object: &str, name: &str, value: &str) -> String {
    let (headers, message) = object.split_once("\n\n").unwrap_or((object, ""));
    let mut kept = Vec::new();
    let mut in_signature = false;
    for line in headers.lines() {
        // A header's continuation lines start with a space.
        if in_signature && line.starts_with(' ') {
            continue;
        }
        in_signature = line.starts_with("gpgsig ") || line.starts_with("gpgsig-sha256 ");
        if in_signature {
            continue;
        }
        match line.strip_prefix(name) {
            Some(rest) if rest.starts_with(' ') => kept.push(format!("{name} {value}")),
            _ => kept.push(line.to_owned()),
        }
    }
    format!("{}\n\n{message}", kept.join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::DiffSide;
    use crate::test_support::open_repo;
    use pretty_assertions::assert_eq;

    #[test]
    fn sets_a_header_and_drops_the_signature() {
        let object = "tree t1\nparent p1\nauthor a\ngpgsig -----BEGIN\n line\n -----END\ncommitter c\n\nmessage\n";
        assert_eq!(
            with_header(object, "parent", "p2"),
            "tree t1\nparent p2\nauthor a\ncommitter c\n\nmessage\n"
        );
    }

    #[test]
    fn applies_a_patch_of_a_commit_back_out_and_in_again() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let git = |args: &[&str]| crate::test_support::git(dir.path(), args);
        git(&["init", "-q", "-b", "main"])?;
        std::fs::write(dir.path().join("a"), "one\n")?;
        git(&["add", "a"])?;
        git(&["commit", "-q", "-m", "one"])?;
        std::fs::write(dir.path().join("a"), "one\ntwo\n")?;
        git(&["commit", "-q", "-am", "two"])?;
        let repo = open_repo(dir.path())?;
        let head = repo.head_hash()?;
        let options = DiffOptions {
            color: false,
            ext_diff: false,
            context: 3,
            rename_threshold: 50,
            ignore_whitespace: false,
            extra_args: Vec::new(),
            order: None,
        };
        let diff = repo
            .commit_plain_diffs(&head, &[b"a".as_bstr()], &options)?
            .concat();
        assert!(diff.ends_with("@@ -1 +1,2 @@\n one\n+two\n"), "{diff}");
        repo.apply_patch(&diff, true)?;
        assert_eq!(std::fs::read_to_string(dir.path().join("a"))?, "one\n");
        let staged = repo.plain_diff(&[b"a".as_bstr()], DiffSide::Staged, &options)?;
        assert!(staged.contains("-two"), "into the index too");
        git(&["commit", "-q", "--amend", "--no-edit", "--allow-empty"])?;
        assert!(
            repo.diff_head_to(&head)?
                .ends_with("@@ -1 +1,2 @@\n one\n+two\n")
        );
        let copy = repo.copy_commit_with_patch_in_parent(&head, &diff)?;
        assert_eq!(git(&["show", &format!("{copy}^:a")])?, "one\ntwo\n");
        Ok(())
    }

    #[test]
    fn diffs_a_renamed_file_as_a_rename() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let git = |args: &[&str]| crate::test_support::git(dir.path(), args);
        git(&["init", "-q", "-b", "main"])?;
        std::fs::write(dir.path().join("a"), "one\ntwo\nthree\nfour\n")?;
        git(&["add", "a"])?;
        git(&["commit", "-q", "-m", "one"])?;
        git(&["mv", "a", "b"])?;
        std::fs::write(dir.path().join("b"), "one\ntwo\nthree\nfour\nfive\n")?;
        git(&["commit", "-q", "-am", "two"])?;
        let repo = open_repo(dir.path())?;
        let options = DiffOptions {
            color: false,
            ext_diff: false,
            context: 3,
            rename_threshold: 50,
            ignore_whitespace: false,
            extra_args: Vec::new(),
            order: None,
        };
        let head = repo.head_hash()?;
        let diffs = repo.commit_plain_diffs(&head, &[b"b".as_bstr()], &options)?;
        let diff = diffs.concat();
        assert!(diff.contains("rename from a\nrename to b\n"), "{diff}");
        assert!(diff.ends_with(" four\n+five\n"), "{diff}");
        let unchanged = repo.commit_plain_diffs(&head, &[b"c".as_bstr()], &options);
        assert!(
            unchanged.is_err_and(|error| error.to_string().starts_with("c isn't among the files")),
            "a path the commit doesn't change"
        );
        std::fs::write(dir.path().join("b"), "one\ntwo\nthree\nfour\nfive\nsix\n")?;
        git(&["commit", "-q", "-am", "three"])?;
        let first = git(&["rev-parse", "HEAD~2"])?;
        let range = repo.range_plain_diffs(
            Some(first.trim()),
            &repo.head_hash()?,
            &[b"b".as_bstr()],
            &options,
        )?;
        let range = range.concat();
        assert!(range.contains("rename from a\nrename to b\n"), "{range}");
        assert!(range.ends_with(" four\n+five\n+six\n"), "{range}");
        Ok(())
    }

    fn stop() -> RebaseStop {
        RebaseStop {
            base: Some("base".into()),
            edit: TodoEdit::Break(Vec::new()),
        }
    }

    fn rebase_step(keep_emptied: bool) -> PatchStep {
        PatchStep::Rebase {
            stop: stop(),
            keep_emptied,
        }
    }

    fn apply(patch: &str, reverse: bool) -> PatchStep {
        PatchStep::Apply {
            patch: PatchText::Text(patch.into()),
            reverse,
        }
    }

    const TAKEN: PatchStep = PatchStep::Apply {
        patch: PatchText::Taken,
        reverse: false,
    };

    #[test]
    fn plans_each_move_of_a_patch_as_lazygit_does() {
        let steps = |op: PatchOp| op.steps("c1", "fwd".into(), "rev".into());
        let take_out = [rebase_step(false), apply("rev", true), PatchStep::AmendHead];
        assert_eq!(
            steps(PatchOp::Remove(stop())),
            [&take_out[..], &[PatchStep::Continue]].concat()
        );
        assert_eq!(
            steps(PatchOp::IntoIndex(stop())),
            [
                &[PatchStep::Stash(
                    "Auto-stashing changes for moving custom patch to index from c1".into()
                )][..],
                &take_out,
                &[
                    PatchStep::TakeDiffTo("c1".into()),
                    PatchStep::Continue,
                    TAKEN,
                    PatchStep::StashPop(None)
                ]
            ]
            .concat()
        );
        let commit = PatchStep::Commit {
            summary: "s".into(),
            description: "d".into(),
        };
        assert_eq!(
            steps(PatchOp::NewCommit {
                stop: stop(),
                summary: "s".into(),
                description: "d".into()
            }),
            [
                &take_out[..],
                &[
                    PatchStep::TakeDiffTo("c1".into()),
                    TAKEN,
                    commit.clone(),
                    PatchStep::Continue
                ]
            ]
            .concat()
        );
        let put_before = [
            rebase_step(true),
            PatchStep::PickCopyWithPatch {
                hash: "c1".into(),
                patch: "fwd".into(),
            },
            apply("fwd", false),
        ];
        assert_eq!(
            steps(PatchOp::NewCommitBefore {
                stop: stop(),
                summary: "s".into(),
                description: "d".into()
            }),
            [&put_before[..], &[commit, PatchStep::Continue]].concat()
        );
        assert_eq!(
            steps(PatchOp::MoveDown(stop())),
            [
                &put_before[..],
                &[PatchStep::AmendHead, PatchStep::Continue]
            ]
            .concat()
        );
        assert_eq!(
            steps(PatchOp::MoveUp {
                stop: stop(),
                target: "c0".into()
            }),
            [
                &[rebase_step(true), apply("rev", true), PatchStep::AmendHead][..],
                &[
                    PatchStep::TakeDiffTo("c1".into()),
                    PatchStep::Continue,
                    PatchStep::ChangeCommit {
                        hash: "c0".into(),
                        onto: None
                    },
                    TAKEN,
                    PatchStep::AmendHead,
                    PatchStep::Continue
                ]
            ]
            .concat()
        );
    }
}

//! Staging and unstaging changes, and discarding them from the working tree.

use std::path::PathBuf;

use anyhow::{Context as _, Result};
use poorgit_config as config;
use poorgit_diff::{ChangeLine, DiffLine, FileLines, Staging};
use poorgit_git::bstr::{BStr, BString, ByteSlice};
use poorgit_git::{DiffSide, DiscardLoss, Discards, File, Repo, Reset, ResetMode, loses_more};
use poorgit_renderer::{
    EntityStagingCommand, EntityStagingValues, diff_options, entity_staging_command,
    run_entity_patch_command, run_entity_stage_command,
};

use crate::error_text;

/// Why a discard or stash didn't happen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LossFailure {
    /// It would lose these, which weren't accepted.
    Losing(Vec<DiscardLoss>),
    Failed(String),
}

impl LossFailure {
    /// Whether the user can accept what would be lost and try again.
    pub(crate) fn is_question(&self) -> bool {
        matches!(self, Self::Losing(_))
    }
}

impl From<anyhow::Error> for LossFailure {
    fn from(error: anyhow::Error) -> Self {
        Self::Failed(error_text(error))
    }
}

/// A file of the files panel, on the side of its diff that a pane shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PaneFile {
    pub path: BString,
    pub previous_path: Option<BString>,
    pub side: DiffSide,
}

impl PaneFile {
    /// The one of `files` at `path` whose diff on `side` is shown, `side` being any for changes
    /// that aren't staged.
    pub fn find<'a>(
        files: impl IntoIterator<Item = &'a File>,
        side: DiffSide,
        path: &str,
    ) -> Result<Self, String> {
        let is_staged = side == DiffSide::Staged;
        let mut files = files.into_iter().filter(|file| file.path == path);
        // An untracked file comes after the deleted one it replaces.
        let file = if is_staged {
            files.next()
        } else {
            files.last()
        };
        let file = file.ok_or_else(|| format!("{path} isn't among the files with changes"))?;
        Ok(Self {
            path: file.path.clone(),
            previous_path: file.previous_path.clone(),
            side: if is_staged {
                DiffSide::Staged
            } else if file.is_untracked() {
                DiffSide::Untracked
            } else {
                DiffSide::Unstaged
            },
        })
    }

    /// Its path, and the one it had before a rename, so that git diffs it as one.
    pub fn paths(&self) -> Vec<&BStr> {
        [Some(&self.path), self.previous_path.as_ref()]
            .into_iter()
            .flatten()
            .map(AsRef::as_ref)
            .collect()
    }
}

/// The change lines of one file that are selected, on the side that `file` says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelectedLines {
    pub file: PaneFile,
    pub lines: Vec<ChangeLine>,
}

impl SelectedLines {
    /// The changes among the diff lines `selected`, by file, of the diff of `files` on `side`.
    pub fn of<'a>(
        selected: impl IntoIterator<Item = &'a DiffLine>,
        files: impl IntoIterator<Item = &'a File>,
        side: DiffSide,
    ) -> Result<Vec<Self>, String> {
        let files: Vec<&File> = files.into_iter().collect();
        FileLines::of_changes(selected)
            .into_iter()
            .map(|FileLines { path, changes, .. }| {
                Ok(Self {
                    file: PaneFile::find(files.iter().copied(), side, &path)?,
                    lines: changes,
                })
            })
            .collect()
    }
}

/// An entity of a file to stage, or to unstage when it is on the staged side: the change
/// `units` of it, or none for all of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EntityStaging {
    pub file: PaneFile,
    pub entity: String,
    pub units: Vec<u32>,
}

impl EntityStaging {
    /// The entities, or `by_unit` the change units, that the diff lines `selected` belong to, of
    /// the diff of `files` on `side`. None where the renderer states no entities.
    pub fn of<'a>(
        selected: impl IntoIterator<Item = &'a DiffLine>,
        by_unit: bool,
        files: impl IntoIterator<Item = &'a File>,
        side: DiffSide,
    ) -> Result<Vec<Self>, String> {
        let files: Vec<&File> = files.into_iter().collect();
        poorgit_diff::entity_targets(selected, by_unit)
            .into_iter()
            .map(|target| {
                Ok(Self {
                    file: PaneFile::find(files.iter().copied(), side, &target.path)?,
                    entity: target.entity,
                    units: target.units,
                })
            })
            .collect()
    }
}

/// What may lose something in the working tree for good, as lazygit's discard menu does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiscardOp {
    /// The changes of `files`, and the directories among `directories` that leaves empty.
    Files {
        discards: Discards,
        files: Vec<File>,
        directories: Vec<BString>,
    },
    /// These lines of the working tree's diff, once confirmed if it is to `ask`.
    Lines {
        files: Vec<SelectedLines>,
        ask: bool,
    },
    /// The uncommitted changes of the submodule at this path.
    Submodule(String),
    /// The submodule of this name with its history, once confirmed.
    RemoveSubmodule(String),
    /// What each submodule has checked out, for git to forget them until they are initialised.
    DeinitSubmodules,
    /// The linked worktree at this path, in full.
    Worktree(PathBuf),
    /// What is in the way of the file or directory `path` as commit `hash` has it.
    Checkout {
        hash: String,
        path: BString,
    },
    Reset(Reset),
}

impl DiscardOp {
    /// The action it is for, as lazygit words it, once it has been found to lose nothing that
    /// isn't accepted.
    pub fn action(&self) -> &'static str {
        match self {
            DiscardOp::Files {
                discards: Discards::All,
                ..
            } => "Discard all changes in selected file(s)",
            DiscardOp::Files {
                discards: Discards::Unstaged,
                ..
            } => "Discard all unstaged changes selected file(s)",
            // As lazygit logs it.
            DiscardOp::Lines { .. } => "Apply patch",
            DiscardOp::Submodule(_) => "Reset submodule",
            DiscardOp::RemoveSubmodule(_) => "Remove submodule",
            DiscardOp::DeinitSubmodules => "Bulk deinitialise submodules",
            DiscardOp::Worktree(_) => "Remove worktree",
            DiscardOp::Checkout { .. } => "Checkout file",
            DiscardOp::Reset(reset) => match reset {
                Reset::To { mode, .. } => match mode {
                    ResetMode::Soft => "Soft reset",
                    ResetMode::Mixed => "Mixed reset",
                    ResetMode::Hard => "Hard reset",
                },
                Reset::Everything => "Nuke working tree",
                Reset::Unstaged => "Discard unstaged file changes",
                Reset::Untracked => "Remove untracked files",
                Reset::Staged => "Remove staged files",
            },
        }
    }
}

/// The selected lines of a file, found again in its plain `diff`.
struct FoundLines<'a> {
    file: &'a PaneFile,
    diff: String,
    staging: Staging,
}

/// Finds the lines of `files` in each file's plain diff, for a patch of them to be applied, in
/// reverse where `reverse` says so of their side. Fails if those of any file are gone, so that
/// every file can be left as it was.
fn find_lines<'a>(
    repo: &Repo,
    git: &config::Git,
    files: &'a [SelectedLines],
    reverse: impl Fn(DiffSide) -> bool,
) -> Result<Vec<FoundLines<'a>>> {
    let options = diff_options(None, git);
    files
        .iter()
        .map(|SelectedLines { file, lines }| {
            let diff = repo.diffs().plain(&file.paths(), file.side, &options)?;
            let path = file.path.to_str().with_context(|| {
                format!(
                    "can't make a patch of lines of {}, whose path isn't UTF-8",
                    file.path
                )
            })?;
            let staging = poorgit_diff::staging(&diff, lines, path, reverse(file.side))
                .with_context(|| format!("{path} has changed since its diff was shown"))?;
            Ok(FoundLines {
                file,
                diff,
                staging,
            })
        })
        .collect()
}

/// Stages the lines of `files`, or unstages those on the staged side.
pub fn stage(repo: &Repo, git: &config::Git, files: &[SelectedLines]) -> Result<()> {
    let is_staged = |side| side == DiffSide::Staged;
    for FoundLines { file, staging, .. } in find_lines(repo, git, files, is_staged)? {
        match staging {
            Staging::WholeFile => stage_whole_file(repo, file)?,
            Staging::Lines(patch) => repo
                .working_tree()
                .apply_to_index(&patch, is_staged(file.side))?,
        }
    }
    Ok(())
}

/// Stages the changes of the files `shown`, or unstages them if there is nothing left to stage,
/// saying which with `started`.
pub fn toggle_staged(
    repo: &Repo,
    git: &config::Git,
    shown: &[File],
    started: impl FnOnce(&'static str),
) -> Result<()> {
    let files = repo
        .working_tree()
        .changes_to(shown, git.rename_similarity_threshold)?;
    let stageable = repo.working_tree().stageable(&files)?;
    if stageable.is_empty() {
        started("Unstage file");
        repo.working_tree().unstage_files(&files)
    } else {
        started("Stage file");
        repo.working_tree().stage_files(&stageable)
    }
}

/// What discarding the lines of `files` from the working tree takes.
struct LinesDiscard {
    /// Makes the changes to discard.
    patch: String,
    /// The files that go whole, of which the index has only that they are to be added.
    new: Vec<BString>,
}

fn plan_discarding_lines(
    repo: &Repo,
    git: &config::Git,
    files: &[SelectedLines],
) -> Result<LinesDiscard> {
    let mut discard = LinesDiscard {
        patch: String::new(),
        new: Vec::new(),
    };
    for FoundLines {
        file,
        diff,
        staging,
    } in find_lines(repo, git, files, |_| true)?
    {
        let path = &file.path;
        if repo.working_tree().is_submodule(path.as_bstr())? {
            anyhow::bail!(
                "{path} is a submodule. Discard its changes from the files panel instead."
            );
        }
        match staging {
            // Unlike a patch of its lines, git's own says whether the file is new, deleted, renamed
            // or of another mode.
            Staging::WholeFile => {
                let mut header = diff.lines().take_while(|line| !line.starts_with("@@"));
                if file.side == DiffSide::Unstaged
                    && header.any(|line| {
                        line.starts_with("new file mode ") || line.starts_with("rename to ")
                    })
                {
                    discard.new.push(path.clone());
                }
                discard.patch.push_str(&diff);
            }
            Staging::Lines(patch) => discard.patch.push_str(&patch),
        }
    }
    Ok(discard)
}

/// Stages `stagings`, or unstages those on the staged side, with the `renderer`'s
/// `entityStageCommand`, or else the patches its `entityPatchCommand` prints, and gives the
/// warnings they gave. Each entity is asked for once the one before it is staged, since the
/// renderer numbers units from the index as it then is.
pub fn stage_entities(
    repo: &Repo,
    git: &config::Git,
    renderer: usize,
    stagings: &[EntityStaging],
) -> Result<Vec<String>> {
    let renderer = git
        .diff_renderers
        .get(renderer)
        .context("The diff renderer has no entityStageCommand or entityPatchCommand")?;
    let options = diff_options(None, git);
    let mut warnings: Vec<String> = Vec::new();
    for EntityStaging {
        file,
        entity,
        units,
    } in stagings
    {
        let utf8 = |path: &BString| {
            path.to_str()
                .map(str::to_owned)
                .with_context(|| format!("can't stage an entity of {path}, whose path isn't UTF-8"))
        };
        let unstage = file.side == DiffSide::Staged;
        let path = utf8(&file.path)?;
        let old_path = match &file.previous_path {
            Some(previous_path) if unstage => Some(utf8(previous_path)?),
            _ => None,
        };
        let command = entity_staging_command(
            renderer,
            &EntityStagingValues {
                entity,
                units,
                path: &path,
                old_path: old_path.as_deref(),
                unstage,
            },
        )?;
        let given = match command {
            EntityStagingCommand::Stage(command) => {
                run_entity_stage_command(&command, repo.workdir())?
            }
            EntityStagingCommand::Patch(command) => {
                let patch = run_entity_patch_command(&command, repo.workdir())?;
                // A patch of every change the file has on this side is the file staged as a
                // whole, which applying it is not for a new, deleted or renamed file.
                let diff = repo.diffs().plain(&file.paths(), file.side, &options)?;
                if poorgit_diff::makes_every_change(&patch.patch, &diff, unstage) {
                    stage_whole_file(repo, file)?;
                } else {
                    // The command prints the reversed patch itself to unstage.
                    repo.working_tree().apply_to_index(&patch.patch, false)?;
                }
                patch.warnings
            }
        };
        for warning in given {
            if !warnings.contains(&warning) {
                warnings.push(warning);
            }
        }
    }
    Ok(warnings)
}

/// Stages `file` as a whole, or unstages it on the staged side.
fn stage_whole_file(repo: &Repo, file: &PaneFile) -> Result<()> {
    if file.side == DiffSide::Staged {
        repo.working_tree().unstage(&file.paths())
    } else {
        repo.working_tree().stage_file(file.path.as_ref())
    }
}

/// Does `op`, saying so with `started`, unless it would lose more than is `accepted`.
pub fn discard(
    repo: &Repo,
    git: &config::Git,
    op: &DiscardOp,
    accepted: &[DiscardLoss],
    started: impl FnOnce(),
) -> Result<(), LossFailure> {
    let asks = |losses: &[DiscardLoss]| loses_more(losses, accepted);
    match op {
        DiscardOp::Files {
            discards,
            files,
            directories,
        } => {
            let plan = repo.discard().plan(*discards, files, directories)?;
            if asks(plan.losses()) {
                return Err(LossFailure::Losing(plan.losses().to_vec()));
            }
            started();
            repo.discard().carry_out(&plan)?;
        }
        DiscardOp::Lines { files, ask } => {
            let LinesDiscard { patch, new } = plan_discarding_lines(repo, git, files)?;
            if *ask {
                let paths = files.iter().map(|file| file.file.path.to_string());
                let losses = vec![DiscardLoss::Lines {
                    paths: paths.collect(),
                    patch: patch.clone(),
                }];
                if accepted.is_empty() {
                    return Err(LossFailure::Losing(losses));
                }
                // Asking again wouldn't tell what is different.
                if accepted != losses {
                    return Err(LossFailure::Failed(
                        "The changes are different from those you were asked about. Nothing was \
                         discarded."
                            .into(),
                    ));
                }
            }
            started();
            repo.discard().patch(&patch, &new)?;
        }
        DiscardOp::Submodule(path) => {
            started();
            repo.submodules().reset(path.as_bytes().as_bstr())?;
        }
        DiscardOp::RemoveSubmodule(name) => {
            let losses = repo.submodules().losses(name)?;
            if asks(&losses) {
                return Err(LossFailure::Losing(losses));
            }
            started();
            repo.submodules().remove(name, &losses)?;
        }
        DiscardOp::DeinitSubmodules => {
            let losses = repo.submodules().deinit_losses()?;
            if asks(&losses) {
                return Err(LossFailure::Losing(losses));
            }
            started();
            repo.submodules().deinit(&losses)?;
        }
        DiscardOp::Worktree(path) => {
            let losses = repo.worktrees().losses(path)?;
            if asks(&losses) {
                return Err(LossFailure::Losing(losses));
            }
            started();
            repo.worktrees().remove(path, &losses)?;
        }
        DiscardOp::Checkout { hash, path } => {
            let path = path.as_bstr();
            let losses =
                repo.commit_files()
                    .checkout_losses(hash, path, git.rename_similarity_threshold)?;
            if asks(&losses) {
                return Err(LossFailure::Losing(losses));
            }
            started();
            repo.commit_files().checkout(hash, path)?;
        }
        DiscardOp::Reset(reset) => {
            let plan = repo.reset().plan(reset)?;
            if asks(plan.losses()) {
                return Err(LossFailure::Losing(plan.losses().to_vec()));
            }
            started();
            repo.reset().carry_out(&plan)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use poorgit_diff::Kind;
    use poorgit_git::test_support::{git, repo_with};
    use pretty_assertions::assert_eq;

    use super::*;

    fn added(line: u32) -> ChangeLine {
        ChangeLine {
            line,
            deleted: false,
        }
    }

    fn deleted(line: u32) -> ChangeLine {
        ChangeLine {
            line,
            deleted: true,
        }
    }

    fn file(path: &str, side: DiffSide, lines: Vec<ChangeLine>) -> SelectedLines {
        SelectedLines {
            file: PaneFile {
                path: path.into(),
                previous_path: None,
                side,
            },
            lines,
        }
    }

    #[test]
    fn stages_the_files_that_the_selected_lines_change_on_the_side_shown() {
        let status = |short_status: &[u8; 2], path: &str, previous_path: Option<&str>| File {
            short_status: *short_status,
            path: path.into(),
            previous_path: previous_path.map(Into::into),
            conflict_marker_size: 0,
            is_generated: false,
            stamp: None,
        };
        let line = |path: &str, kind, unit| DiffLine {
            path: path.into(),
            kind,
            entity: Some(poorgit_diff::Entity {
                id: format!("{path}::fn"),
                unit,
            }),
        };
        let files = [
            status(b"??", "new", None),
            status(b"R ", "renamed", Some("old")),
        ];
        let context = Kind::Context { new_line: Some(1) };
        let selected = [
            line("renamed", context, None),
            line("new", Kind::Added { new_line: 2 }, Some(1)),
        ];
        let new = PaneFile {
            path: "new".into(),
            previous_path: None,
            side: DiffSide::Untracked,
        };
        assert_eq!(
            SelectedLines::of(&selected, &files, DiffSide::Unstaged),
            Ok(vec![SelectedLines {
                file: new.clone(),
                lines: vec![added(2)]
            }]),
            "not the file only context is selected of"
        );
        assert_eq!(
            EntityStaging::of(&selected, true, &files, DiffSide::Unstaged),
            Ok(vec![entity(new, "new::fn", &[1])])
        );

        let renamed = [line("renamed", Kind::Added { new_line: 1 }, None)];
        let staged = EntityStaging::of(&renamed, false, &files, DiffSide::Staged);
        let file = PaneFile {
            path: "renamed".into(),
            previous_path: Some("old".into()),
            side: DiffSide::Staged,
        };
        assert_eq!(staged, Ok(vec![entity(file, "renamed::fn", &[])]));

        let gone = [line("gone", Kind::Added { new_line: 1 }, None)];
        assert!(SelectedLines::of(&gone, &files, DiffSide::Unstaged).is_err());
    }

    const TEN: &str = "one\ntwo\nthree\nfour\nfive\nsix\nseven\neight\nnine\nten\n";

    #[test]
    fn stages_a_line_then_a_hunk() -> Result<()> {
        let after = "one\ntwo\nADD1\nADD2\nthree\nfour\nfive\nsix\nseven\neight\nNINE\nten\n";
        let (dir, repo) = repo_with(TEN, after)?;
        let git_config = config::Git::default();
        stage(
            &repo,
            &git_config,
            &[file("file1", DiffSide::Unstaged, vec![added(3)])],
        )?;
        assert_eq!(
            git(dir.path(), &["show", ":file1"])?,
            "one\ntwo\nADD1\nthree\nfour\nfive\nsix\nseven\neight\nnine\nten\n"
        );
        stage(
            &repo,
            &git_config,
            &[file(
                "file1",
                DiffSide::Unstaged,
                vec![deleted(10), added(11)],
            )],
        )?;
        assert_eq!(
            git(dir.path(), &["show", ":file1"])?,
            "one\ntwo\nADD1\nthree\nfour\nfive\nsix\nseven\neight\nNINE\nten\n"
        );
        Ok(())
    }

    #[test]
    fn unstages_a_line() -> Result<()> {
        let after = "one\ntwo\nADD1\nADD2\nthree\nfour\nfive\nsix\nseven\neight\nnine\nten\n";
        let (dir, repo) = repo_with(TEN, after)?;
        git(dir.path(), &["add", "file1"])?;
        stage(
            &repo,
            &config::Git::default(),
            &[file("file1", DiffSide::Staged, vec![added(4)])],
        )?;
        assert_eq!(
            git(dir.path(), &["show", ":file1"])?,
            "one\ntwo\nADD1\nthree\nfour\nfive\nsix\nseven\neight\nnine\nten\n"
        );
        Ok(())
    }

    #[test]
    fn unstages_a_file_and_the_directory_that_took_each_others_place() -> Result<()> {
        let (dir, repo) = repo_with("one\n", "one\n")?;
        let path = dir.path();
        std::fs::create_dir(path.join("dir"))?;
        for name in ["dir/y", "was_file"] {
            std::fs::write(path.join(name), "old\n")?;
        }
        git(path, &["add", "."])?;
        git(path, &["commit", "-q", "-m", "two"])?;
        std::fs::remove_dir_all(path.join("dir"))?;
        std::fs::remove_file(path.join("was_file"))?;
        std::fs::create_dir(path.join("was_file"))?;
        for name in ["dir", "was_file/new"] {
            std::fs::write(path.join(name), "new\nnewer\n")?;
        }
        git(path, &["add", "-A"])?;
        let unstage = |path: &str, lines| {
            let files = [file(path, DiffSide::Staged, lines)];
            stage(&repo, &config::Git::default(), &files)
        };
        unstage("dir", vec![added(1)])?;
        assert_eq!(git(path, &["show", ":dir"])?, "newer\n");
        unstage("dir", vec![added(1)])?;
        assert_eq!(
            git(path, &["diff", "--cached", "--name-status", "--no-renames"])?,
            "D\tdir/y\nD\twas_file\nA\twas_file/new\n"
        );
        Ok(())
    }

    #[test]
    fn stages_and_unstages_a_line_that_ends_in_a_carriage_return() -> Result<()> {
        let (dir, repo) = repo_with("one\r\ntwo\r\n", "one\r\nADD1\r\nADD2\r\ntwo\r\n")?;
        let git_config = config::Git::default();
        for (side, index) in [
            (DiffSide::Unstaged, "one\r\nADD1\r\ntwo\r\n"),
            (DiffSide::Staged, "one\r\ntwo\r\n"),
        ] {
            stage(&repo, &git_config, &[file("file1", side, vec![added(2)])])?;
            assert_eq!(git(dir.path(), &["show", ":file1"])?, index);
        }
        Ok(())
    }

    #[test]
    fn stages_part_of_a_block_of_changes() -> Result<()> {
        let before = "a\nold1\nold2\nold3\nz\n";
        let after = "a\nnew1\nnew2\nnew3\nz\n";
        for (name, lines, index) in [
            (
                "first lines",
                vec![deleted(2), added(2)],
                "a\nnew1\nold2\nold3\nz\n",
            ),
            (
                "middle lines",
                vec![deleted(3), added(3)],
                "a\nold1\nnew2\nold3\nz\n",
            ),
            (
                "last lines",
                vec![deleted(4), added(4)],
                "a\nold1\nold2\nnew3\nz\n",
            ),
        ] {
            let (dir, repo) = repo_with(before, after)?;
            stage(
                &repo,
                &config::Git::default(),
                &[file("file1", DiffSide::Unstaged, lines)],
            )?;
            assert_eq!(git(dir.path(), &["show", ":file1"])?, index, "{name}");
        }
        Ok(())
    }

    #[test]
    fn stages_and_unstages_every_line_of_a_new_file_as_the_file() -> Result<()> {
        let (dir, repo) = repo_with(TEN, TEN)?;
        std::fs::write(dir.path().join("new"), "a\nb\n")?;
        let git_config = config::Git::default();
        let every_line = vec![added(1), added(2)];
        stage(
            &repo,
            &git_config,
            &[file("new", DiffSide::Untracked, every_line.clone())],
        )?;
        assert_eq!(git(dir.path(), &["status", "--short"])?, "A  new\n");
        stage(
            &repo,
            &git_config,
            &[file("new", DiffSide::Staged, every_line)],
        )?;
        assert_eq!(
            git(dir.path(), &["status", "--short"])?,
            "?? new\n",
            "untracked again, rather than empty in the index"
        );
        Ok(())
    }

    #[test]
    fn stages_part_of_a_new_file() -> Result<()> {
        let (dir, repo) = repo_with(TEN, TEN)?;
        std::fs::write(dir.path().join("new"), "a\nb\nc\n")?;
        stage(
            &repo,
            &config::Git::default(),
            &[file("new", DiffSide::Untracked, vec![added(1)])],
        )?;
        assert_eq!(git(dir.path(), &["show", ":new"])?, "a\n");
        Ok(())
    }

    #[test]
    fn stages_nothing_when_a_files_lines_are_gone() -> Result<()> {
        let (dir, repo) = repo_with(
            TEN,
            "ONE\ntwo\nthree\nfour\nfive\nsix\nseven\neight\nnine\nten\n",
        )?;
        let error = stage(
            &repo,
            &config::Git::default(),
            &[
                file("file1", DiffSide::Unstaged, vec![added(1)]),
                file("file1", DiffSide::Unstaged, vec![added(9)]),
            ],
        )
        .err()
        .map(|error| error.to_string());
        assert_eq!(
            error.as_deref(),
            Some("file1 has changed since its diff was shown")
        );
        assert_eq!(
            git(dir.path(), &["show", ":file1"])?,
            TEN,
            "the first left alone too"
        );
        Ok(())
    }

    /// Discards the lines of `files`, as confirmed if it is to `ask`.
    fn discard_lines(repo: &Repo, files: Vec<SelectedLines>, ask: bool) -> Result<()> {
        let op = DiscardOp::Lines { files, ask };
        let git_config = config::Git::default();
        let result = discard(repo, &git_config, &op, &[], || ());
        if ask {
            let Err(LossFailure::Losing(losses)) = result else {
                anyhow::bail!("expected to ask what it loses, got {result:?}");
            };
            assert_eq!(discard(repo, &git_config, &op, &losses, || ()), Ok(()));
        } else {
            assert_eq!(result, Ok(()));
        }
        Ok(())
    }

    #[test]
    fn discards_a_line_then_a_hunk_and_leaves_the_index() -> Result<()> {
        let staged = "one\nSTAGED\ntwo\nthree\nfour\nfive\nsix\nseven\n";
        let (dir, repo) = repo_with("one\ntwo\nthree\nfour\nfive\nsix\nseven\n", staged)?;
        git(dir.path(), &["add", "file1"])?;
        let on_disk = dir.path().join("file1");
        std::fs::write(
            &on_disk,
            "one\nSTAGED\ntwo\nADD1\nADD2\nthree\nfour\nfive\nsix\nSEVEN\n",
        )?;
        discard_lines(
            &repo,
            vec![file("file1", DiffSide::Unstaged, vec![added(4)])],
            true,
        )?;
        assert_eq!(
            std::fs::read_to_string(&on_disk)?,
            "one\nSTAGED\ntwo\nADD2\nthree\nfour\nfive\nsix\nSEVEN\n"
        );
        discard_lines(
            &repo,
            vec![file(
                "file1",
                DiffSide::Unstaged,
                vec![deleted(8), added(9)],
            )],
            false,
        )?;
        assert_eq!(
            std::fs::read_to_string(&on_disk)?,
            "one\nSTAGED\ntwo\nADD2\nthree\nfour\nfive\nsix\nseven\n"
        );
        assert_eq!(git(dir.path(), &["show", ":file1"])?, staged);
        Ok(())
    }

    #[test]
    fn discards_every_line_of_a_file_as_the_file() -> Result<()> {
        use std::os::unix::fs::PermissionsExt as _;

        let two = vec![added(1), added(2)];
        for (script, path, side, lines) in [
            (
                "printf 'a\\nb\\n' > new",
                "new",
                DiffSide::Untracked,
                two.clone(),
            ),
            (
                "printf 'a\\nb\\n' > new; git add -N new",
                "new",
                DiffSide::Unstaged,
                two.clone(),
            ),
            (
                "rm file1",
                "file1",
                DiffSide::Unstaged,
                vec![deleted(1), deleted(2)],
            ),
            // Not as the patch of a new file, which would delete it.
            (
                "printf 'a\\nb\\n' > empty",
                "empty",
                DiffSide::Unstaged,
                two,
            ),
        ] {
            let (dir, repo) = repo_with("one\ntwo\n", "one\ntwo\n")?;
            let sh = |script: &str| -> Result<()> {
                let status = std::process::Command::new("sh")
                    .args(["-ec", script])
                    .current_dir(dir.path())
                    .envs(poorgit_git::test_support::ISOLATED)
                    .status()?;
                anyhow::ensure!(status.success(), "{script} failed");
                Ok(())
            };
            sh("chmod +x file1; : > empty; git add .; git commit -qm two")?;
            sh(script)?;
            discard_lines(&repo, vec![file(path, side, lines)], true)?;
            assert_eq!(git(dir.path(), &["status", "--short"])?, "", "{script}");
            assert!(!dir.path().join("new").exists(), "{script}");
            let mode = std::fs::metadata(dir.path().join("file1"))?.permissions();
            assert_eq!(mode.mode() & 0o111, 0o111, "{script}");
        }
        Ok(())
    }

    #[test]
    fn discards_part_of_new_and_deleted_files() -> Result<()> {
        let (dir, repo) = repo_with("one\ntwo\nthree\n", "")?;
        std::fs::remove_file(dir.path().join("file1"))?;
        std::fs::write(dir.path().join("new"), "a\nb\nc\n")?;
        discard_lines(
            &repo,
            vec![
                file("file1", DiffSide::Unstaged, vec![deleted(2)]),
                file("new", DiffSide::Untracked, vec![added(2)]),
            ],
            true,
        )?;
        let read = |name| std::fs::read_to_string(dir.path().join(name));
        assert_eq!(read("file1")?, "two\n");
        assert_eq!(read("new")?, "a\nc\n");
        Ok(())
    }

    #[test]
    fn puts_back_what_there_was_whatever_the_whitespace() -> Result<()> {
        let before = "one\r\ntwo  \r\nthree\r\n";
        let (dir, repo) = repo_with(before, "one\r\nTWO\r\nthree\r\n")?;
        git(dir.path(), &["config", "apply.whitespace", "fix"])?;
        let lines = vec![deleted(2), added(2)];
        discard_lines(&repo, vec![file("file1", DiffSide::Unstaged, lines)], true)?;
        assert_eq!(std::fs::read_to_string(dir.path().join("file1"))?, before);
        Ok(())
    }

    #[test]
    fn discards_nothing_that_wasnt_asked_about() -> Result<()> {
        let (dir, repo) = repo_with("one\ntwo\n", "one\nTWO\n")?;
        let new = dir.path().join("new");
        std::fs::write(&new, "a\n")?;
        let git_config = config::Git::default();
        let op = DiscardOp::Lines {
            files: vec![
                file("file1", DiffSide::Unstaged, vec![deleted(2), added(2)]),
                file("new", DiffSide::Untracked, vec![added(1)]),
            ],
            ask: true,
        };
        let Err(LossFailure::Losing(losses)) = discard(&repo, &git_config, &op, &[], || ()) else {
            anyhow::bail!("expected to ask what it loses");
        };
        assert!(
            matches!(&losses[..], [DiscardLoss::Lines { paths, .. }] if paths == &["file1", "new"])
        );
        std::fs::write(&new, "b\n")?;
        let error = discard(&repo, &git_config, &op, &losses, || ());
        assert_eq!(
            error,
            Err(LossFailure::Failed(
                "The changes are different from those you were asked about. Nothing was discarded."
                    .into()
            ))
        );
        assert_eq!(std::fs::read_to_string(&new)?, "b\n");
        let file1 = std::fs::read_to_string(dir.path().join("file1"))?;
        assert_eq!(file1, "one\nTWO\n", "the file that hasn't changed too");
        Ok(())
    }

    #[test]
    fn refuses_to_discard_the_lines_of_a_submodule() -> Result<()> {
        let (dir, repo) = repo_with("one\n", "one\n")?;
        let commit = ["commit", "-q", "--allow-empty", "-m", "inner"];
        let inner = dir.path().join("inner");
        git(dir.path(), &["init", "-q", "inner"])?;
        git(&inner, &commit)?;
        git(dir.path(), &["add", "inner"])?;
        git(&inner, &commit)?;
        let checked_out = git(&inner, &["rev-parse", "HEAD"])?;
        let lines = vec![deleted(1), added(1)];
        let files = vec![file("inner", DiffSide::Unstaged, lines)];
        let error = discard_lines(&repo, files, true).err();
        assert!(error.is_some_and(|error| error.to_string().contains("is a submodule")));
        assert_eq!(git(&inner, &["rev-parse", "HEAD"])?, checked_out);
        Ok(())
    }

    /// The fork's stand-in for an `entityPatchCommand`: it prints the patch it is asked for,
    /// written for an index with none of file1's changes or all of its `early` entity's, and
    /// records what it was asked for in `calls`.
    const ENTITY_PATCH_SCRIPT: &str = r#"#!/bin/sh
printf '%s|%s|%s|%s|%s\n' "$1" "$2" "$3" "$4" "$5" >> "$(dirname "$0")/calls"
case "$1|$3" in
'file2::fn::all|false')
printf '%s\n' 'diff --git a/file2 b/file2' '--- a/file2' '+++ b/file2' '@@ -0,0 +1,2 @@' '+a' '+b'
exit 0 ;;
'file2::fn::all|true')
printf '%s\n' 'diff --git a/file2 b/file2' '--- a/file2' '+++ b/file2' '@@ -1,2 +0,0 @@' '-a' '-b'
exit 0 ;;
esac
echo "diff --git a/file1 b/file1"
echo "--- a/file1"
echo "+++ b/file1"
case "$1|$2|$3" in
'file1::fn::early;1||false' | 'file1::fn::early;1|1 2|false') cat <<'PATCH'
@@ -2,4 +2,4 @@
 two
-three
-four
+THREE
+FOUR
 five
PATCH
;;
'file1::fn::early;1|1|false') cat <<'PATCH'
@@ -2,3 +2,3 @@
 two
-three
+THREE
 four
PATCH
;;
'file1::fn::early;1||true') cat <<'PATCH'
@@ -2,4 +2,4 @@
 two
-THREE
-FOUR
+three
+four
 five
PATCH
;;
'file1::fn::early;1|1|true') cat <<'PATCH'
@@ -2,3 +2,3 @@
 two
-THREE
+three
 FOUR
PATCH
;;
'file1::fn::late||false') cat <<'PATCH'
@@ -8,3 +8,3 @@
 eight
-nine
+NINE
 ten
PATCH
echo "warning: usesIntroduced: NINE is used by nothing staged" >&2
echo "not a warning" >&2
;;
*) echo "no patch for $1|$2|$3" >&2; exit 1 ;;
esac
"#;

    const AFTER: &str = "one\ntwo\nTHREE\nFOUR\nfive\nsix\nseven\neight\nNINE\nten\n";

    /// The stand-in's directory, and the git config with a renderer that runs it.
    fn entity_patcher() -> Result<(tempfile::TempDir, config::Git)> {
        let dir = tempfile::tempdir()?;
        let script = dir.path().join("entity-patch.sh");
        std::fs::write(&script, ENTITY_PATCH_SCRIPT)?;
        let renderer = config::DiffRenderer {
            command: "cat".into(),
            entity_patch_command: format!(
                "sh {} {{{{ entity }}}} \"{{{{ units }}}}\" {{{{ staged }}}} {{{{ path }}}} \
                 {{{{ oldPath }}}}",
                script.display()
            ),
            ..config::DiffRenderer::default()
        };
        let git = config::Git {
            diff_renderers: vec![renderer],
            ..config::Git::default()
        };
        Ok((dir, git))
    }

    fn calls(dir: &tempfile::TempDir) -> Result<String> {
        Ok(std::fs::read_to_string(dir.path().join("calls"))?)
    }

    fn entity(file: PaneFile, entity: &str, units: &[u32]) -> EntityStaging {
        EntityStaging {
            file,
            entity: entity.into(),
            units: units.to_vec(),
        }
    }

    fn file1(side: DiffSide) -> PaneFile {
        PaneFile {
            path: "file1".into(),
            previous_path: None,
            side,
        }
    }

    #[test]
    fn stages_an_entity_and_gives_its_warnings() -> Result<()> {
        let (patcher, git_config) = entity_patcher()?;
        let (dir, repo) = repo_with(TEN, AFTER)?;
        let staging = entity(file1(DiffSide::Unstaged), "file1::fn::late", &[]);
        let warnings = stage_entities(&repo, &git_config, 0, &[staging])?;
        assert_eq!(warnings, ["usesIntroduced: NINE is used by nothing staged"]);
        assert_eq!(
            git(dir.path(), &["show", ":file1"])?,
            "one\ntwo\nthree\nfour\nfive\nsix\nseven\neight\nNINE\nten\n"
        );
        assert_eq!(calls(&patcher)?, "file1::fn::late||false|file1|\n");
        Ok(())
    }

    #[test]
    fn stages_with_the_entity_stage_command_in_place_of_a_patch() -> Result<()> {
        let (patcher, mut git_config) = entity_patcher()?;
        let renderer = git_config
            .diff_renderers
            .first_mut()
            .context("a renderer")?;
        renderer.entity_stage_command =
            format!("{} | git apply --cached", renderer.entity_patch_command);
        renderer.entity_patch_command = "echo 'no patch command' >&2; exit 1".into();
        let (dir, repo) = repo_with(TEN, AFTER)?;
        let staging = entity(file1(DiffSide::Unstaged), "file1::fn::late", &[]);
        let warnings = stage_entities(&repo, &git_config, 0, &[staging])?;
        assert_eq!(warnings, ["usesIntroduced: NINE is used by nothing staged"]);
        assert_eq!(
            git(dir.path(), &["show", ":file1"])?,
            "one\ntwo\nthree\nfour\nfive\nsix\nseven\neight\nNINE\nten\n"
        );
        assert_eq!(calls(&patcher)?, "file1::fn::late||false|file1|\n");
        Ok(())
    }

    #[test]
    fn stages_change_units() -> Result<()> {
        for (units, index) in [
            (
                &[1][..],
                "one\ntwo\nTHREE\nfour\nfive\nsix\nseven\neight\nnine\nten\n",
            ),
            (
                &[1, 2],
                "one\ntwo\nTHREE\nFOUR\nfive\nsix\nseven\neight\nnine\nten\n",
            ),
        ] {
            let (patcher, git_config) = entity_patcher()?;
            let (dir, repo) = repo_with(TEN, AFTER)?;
            let staging = entity(file1(DiffSide::Unstaged), "file1::fn::early;1", units);
            stage_entities(&repo, &git_config, 0, &[staging])?;
            assert_eq!(git(dir.path(), &["show", ":file1"])?, index, "{units:?}");
            let units: Vec<String> = units.iter().map(u32::to_string).collect();
            assert_eq!(
                calls(&patcher)?,
                format!("file1::fn::early;1|{}|false|file1|\n", units.join(" "))
            );
        }
        Ok(())
    }

    #[test]
    fn unstages_a_unit_or_an_entity() -> Result<()> {
        for (units, index) in [
            (
                &[1][..],
                "one\ntwo\nthree\nFOUR\nfive\nsix\nseven\neight\nnine\nten\n",
            ),
            (&[], TEN),
        ] {
            let (_patcher, git_config) = entity_patcher()?;
            let (dir, repo) = repo_with(TEN, AFTER)?;
            std::fs::write(
                dir.path().join("file1"),
                "one\ntwo\nTHREE\nFOUR\nfive\nsix\nseven\neight\nnine\nten\n",
            )?;
            git(dir.path(), &["add", "file1"])?;
            std::fs::write(dir.path().join("file1"), AFTER)?;
            let staging = entity(file1(DiffSide::Staged), "file1::fn::early;1", units);
            stage_entities(&repo, &git_config, 0, &[staging])?;
            assert_eq!(git(dir.path(), &["show", ":file1"])?, index, "{units:?}");
        }
        Ok(())
    }

    #[test]
    fn reports_a_failing_entity_patch_command_and_stages_nothing() -> Result<()> {
        let (_patcher, git_config) = entity_patcher()?;
        let (dir, repo) = repo_with(TEN, AFTER)?;
        let staging = entity(file1(DiffSide::Unstaged), "file1::fn::late", &[1]);
        let error = stage_entities(&repo, &git_config, 0, &[staging])
            .map_or_else(|error| format!("{error:#}"), |_| "no error".into());
        assert_eq!(
            error,
            "The entityPatchCommand failed: no patch for file1::fn::late|1|false"
        );
        assert_eq!(git(dir.path(), &["show", ":file1"])?, TEN);
        Ok(())
    }

    #[test]
    fn stages_and_unstages_an_entity_that_is_all_of_a_new_file_as_the_file() -> Result<()> {
        let (_patcher, git_config) = entity_patcher()?;
        let (dir, repo) = repo_with(TEN, TEN)?;
        std::fs::write(dir.path().join("file2"), "a\nb\n")?;
        let file2 = |side| PaneFile {
            path: "file2".into(),
            previous_path: None,
            side,
        };
        let staging = entity(file2(DiffSide::Untracked), "file2::fn::all", &[]);
        stage_entities(&repo, &git_config, 0, &[staging])?;
        assert_eq!(git(dir.path(), &["status", "--short"])?, "A  file2\n");
        let staging = entity(file2(DiffSide::Staged), "file2::fn::all", &[]);
        stage_entities(&repo, &git_config, 0, &[staging])?;
        assert_eq!(
            git(dir.path(), &["status", "--short"])?,
            "?? file2\n",
            "untracked again, not an empty file in the index"
        );
        Ok(())
    }
}

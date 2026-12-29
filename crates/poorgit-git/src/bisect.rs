//! Finding the commit that brought a change with `git bisect`, as lazygit's `BisectCommands`.

use std::collections::HashMap;
use std::path::Path;

use anyhow::Result;
use gix::ObjectId;
use gix::bstr::ByteSlice;

use crate::command::check_output;
use crate::{Refs, Repo};

/// The bisect under way.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bisect {
    pub terms: BisectTerms,
    pub state: BisectState,
    /// What the bisect knows of commits, by hash. It has ruled out any other.
    pub marks: HashMap<String, BisectMark>,
    /// The branch or commit whose log has the commits bisected, once git knows where they end: the
    /// one checked out before, unless it doesn't have them.
    pub log_from: Option<String>,
}

/// What git calls the commits with the change, and those from before it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BisectTerms {
    pub old: String,
    pub new: String,
}

impl Default for BisectTerms {
    fn default() -> Self {
        Self {
            old: "good".into(),
            new: "bad".into(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BisectState {
    /// Git has yet to be told of a commit with the change and one without it.
    Started,
    /// Git wants to know whether this commit has the change.
    Testing {
        commit: String,
        /// Whether it is checked out: git fails to where it would overwrite changes.
        checked_out: bool,
    },
    /// The first of these brought the change, or if some were skipped, any of them may have.
    Found(Vec<FoundCommit>),
    /// Git gave up, as when the change was there before the commit said not to have it.
    Stuck,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FoundCommit {
    pub hash: String,
    pub subject: String,
}

/// What a bisect knows of a commit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BisectMark {
    /// It has the change.
    New,
    /// It doesn't have it.
    Old,
    Skipped,
    /// It is the one to test.
    Current,
    /// It may be the one that brought the change.
    Candidate,
}

impl Bisect {
    /// Whether git knows of a commit with the change and of one without it, and so which commits
    /// to look between.
    pub fn is_searching(&self) -> bool {
        self.state != BisectState::Started
    }

    /// The commit to look at now: the one to test, or the oldest known to have the change once
    /// none is left to test.
    pub fn commit_to_look_at(&self) -> Option<&str> {
        match &self.state {
            BisectState::Started => None,
            BisectState::Testing { commit, .. } => Some(commit),
            BisectState::Found(_) | BisectState::Stuck => {
                let mut marks = self.marks.iter();
                let (hash, _) = marks.find(|(_, mark)| **mark == BisectMark::New)?;
                Some(hash)
            }
        }
    }
}

/// The branch that the bisect under way in the worktree of `git_dir` started from, or the commit if
/// none was checked out.
pub(crate) fn start_in(git_dir: &Path) -> Option<String> {
    let start = std::fs::read_to_string(git_dir.join("BISECT_START")).ok()?;
    Some(start.trim().to_owned())
}

/// Finding the commit that broke something.
#[derive(Clone, Copy)]
pub struct RepoBisect<'repo> {
    repo: &'repo Repo,
}

impl Repo {
    /// The bisect under way, and starting one.
    pub fn bisect(&self) -> RepoBisect<'_> {
        RepoBisect { repo: self }
    }
}

impl RepoBisect<'_> {
    /// The bisect under way, with its marks as `refs` has them.
    pub fn current(&self, refs: &Refs) -> Result<Option<Bisect>> {
        let git_dir = self.repo.gix.git_dir();
        let Some(start) = start_in(git_dir) else {
            return Ok(None);
        };
        // Git writes them once the first commit is marked.
        let terms = std::fs::read_to_string(git_dir.join("BISECT_TERMS")).ok();
        let terms = terms
            .as_deref()
            .and_then(|terms| terms.split_once('\n'))
            .map(|(new, old)| BisectTerms {
                old: old.trim().to_owned(),
                new: new.to_owned(),
            })
            .unwrap_or_default();

        let mut marked: HashMap<ObjectId, BisectMark> = HashMap::new();
        let mut new = None;
        let mut old = Vec::new();
        let old_prefix = format!("{}-", terms.old);
        for (name, commit) in refs.under("refs/bisect/") {
            let mark = if name == terms.new.as_bytes() {
                new = Some(commit);
                BisectMark::New
            } else if name.starts_with(old_prefix.as_bytes()) {
                old.push(commit);
                BisectMark::Old
            } else {
                BisectMark::Skipped
            };
            marked.insert(commit, mark);
        }
        let by_hash = |marked: HashMap<ObjectId, BisectMark>| {
            let marks = marked.into_iter();
            marks
                .map(|(commit, mark)| (commit.to_string(), mark))
                .collect()
        };
        let Some(new) = new.filter(|_| !old.is_empty()) else {
            return Ok(Some(Bisect {
                terms,
                state: BisectState::Started,
                marks: by_hash(marked),
                log_from: None,
            }));
        };

        let mut range = vec![new.to_string()];
        range.extend(old.iter().map(|old| format!("^{old}")));
        let candidates = self.repo.history().rev_list(&range, usize::MAX)?;
        let is_open = |commit: &ObjectId| !marked.contains_key(commit);
        let expected = self.repo.commit_named("BISECT_EXPECTED_REV").ok();
        let expected = expected.and_then(|hash| ObjectId::from_hex(hash.as_bytes()).ok());
        // First, as git can want to know of where branches split with no candidate left to test.
        let state = if let Some(commit) = expected.filter(is_open) {
            marked.insert(commit, BisectMark::Current);
            BisectState::Testing {
                commit: commit.to_string(),
                checked_out: refs.commit("HEAD") == Some(commit),
            }
        } else if !candidates.is_empty() && !candidates.iter().any(is_open) {
            BisectState::Found(
                (candidates.iter())
                    .map(|commit| {
                        let hash = commit.to_string();
                        let subject = self.repo.history().subject(&hash)?;
                        Ok(FoundCommit { hash, subject })
                    })
                    .collect::<Result<_>>()?,
            )
        } else {
            BisectState::Stuck
        };
        for commit in candidates {
            marked.entry(commit).or_insert(BisectMark::Candidate);
        }
        // The branch may have been deleted since.
        let has_new = match refs.branch_or_commit(&start) {
            Ok(tip) => (self.repo.gix.merge_base(tip, new)?).is_some_and(|base| base == new),
            Err(_) => false,
        };
        Ok(Some(Bisect {
            terms,
            state,
            marks: by_hash(marked),
            log_from: Some(if has_new { start } else { new.to_string() }),
        }))
    }

    /// Starts a bisect that calls commits by `terms`, or by git's own, and marks `revision` as the
    /// term with it, if any. Leaves none under way if that fails.
    pub fn start(&self, terms: Option<&BisectTerms>, mark: Option<(&str, &str)>) -> Result<()> {
        let mut args = vec!["bisect".to_owned(), "start".to_owned()];
        if let Some(BisectTerms { old, new }) = terms {
            args.extend([format!("--term-old={old}"), format!("--term-new={new}")]);
        }
        let started = self.repo.run_git(&args).and_then(|()| match mark {
            Some((revision, term)) => self.mark(revision, term),
            None => Ok(()),
        });
        if started.is_err() && start_in(self.repo.gix.git_dir()).is_some() {
            self.reset()?;
        }
        started
    }

    /// Tells git that `revision` is `term`, one of the bisect's, or that it can't be tested with
    /// `skip`, after which git checks out the next commit to test.
    pub fn mark(&self, revision: &str, term: &str) -> Result<()> {
        let command = self.repo.writing(["bisect", term, revision]);
        let output = command.output()?;
        // It also fails once only skipped commits are left to test, which it says on stdout.
        if !output.stderr.trim().is_empty() {
            check_output(&command.args, output)?;
        }
        Ok(())
    }

    /// Ends the bisect, checking out what was before it.
    pub fn reset(&self) -> Result<()> {
        self.repo.run_git(&["bisect", "reset"])
    }
}

#[cfg(test)]
mod tests {
    use anyhow::Context as _;
    use pretty_assertions::assert_eq;

    use super::*;
    use crate::test_support::{git, isolate, open_repo, seed_repo};
    use crate::{Commit, Head, LogOptions};

    /// A repository on `main` whose commits `c1` to `c8` each change `file`.
    fn scratch(init: &[&str]) -> Result<(tempfile::TempDir, Repo)> {
        isolate();
        let key = format!("bisect:{}", init.join(" "));
        let dir = seed_repo(&key, |path| {
            git(path, &[&["init", "-q", "-b", "main"], init].concat())?;
            commit(path, 1..=8)
        })?;
        let repo = open_repo(dir.path())?;
        Ok((dir, repo))
    }

    fn commit(path: &Path, numbers: impl IntoIterator<Item = u32>) -> Result<()> {
        for number in numbers {
            std::fs::write(path.join("file"), number.to_string())?;
            git(path, &["add", "file"])?;
            git(path, &["commit", "-q", "-m", &format!("c{number}")])?;
        }
        Ok(())
    }

    fn under_way(repo: &Repo) -> Result<Bisect> {
        repo.bisect()
            .current(&repo.refs()?)?
            .context("no bisect under way")
    }

    /// What is known of each commit of the log that the bisect lists, newest first.
    fn marks(repo: &Repo) -> Result<Vec<String>> {
        let bisect = under_way(repo)?;
        let options = LogOptions {
            from: bisect.log_from.as_deref(),
            ..LogOptions::default()
        };
        let commits: Vec<Commit> = repo.history().log(&repo.refs()?, options, 300, &[])?;
        Ok(commits
            .iter()
            .map(|commit| {
                let mark = bisect.marks.get(&commit.hash);
                let mark = mark.map_or_else(String::new, |mark| format!(" {mark:?}"));
                let off_head = if commit.off_head { " off HEAD" } else { "" };
                format!("{}{mark}{off_head}", commit.subject)
            })
            .collect())
    }

    fn found(repo: &Repo) -> Result<Vec<String>> {
        match under_way(repo)?.state {
            BisectState::Found(commits) => {
                Ok(commits.into_iter().map(|commit| commit.subject).collect())
            }
            state => anyhow::bail!("{state:?}"),
        }
    }

    #[test]
    fn finds_the_commit_that_brought_the_change() -> Result<()> {
        for init in [&[][..], &["--ref-format=reftable"]] {
            let (_dir, repo) = scratch(init)?;
            assert_eq!(repo.bisect().current(&repo.refs()?)?, None);

            repo.bisect()
                .start(None, Some(("refs/heads/main", "bad")))?;
            assert_eq!(under_way(&repo)?.state, BisectState::Started);
            assert_eq!(under_way(&repo)?.log_from, None);

            repo.bisect().mark(&repo.commit_named("main~7")?, "good")?;
            assert_eq!(under_way(&repo)?.log_from.as_deref(), Some("main"));
            assert_eq!(
                marks(&repo)?,
                [
                    "c8 New off HEAD",
                    "c7 Candidate off HEAD",
                    "c6 Candidate off HEAD",
                    "c5 Candidate off HEAD",
                    "c4 Current",
                    "c3 Candidate",
                    "c2 Candidate",
                    "c1 Old",
                ]
            );

            repo.bisect().mark(&repo.head_hash()?, "bad")?;
            assert_eq!(
                marks(&repo)?[4..],
                ["c4 New off HEAD", "c3 Current", "c2 Candidate", "c1 Old"]
            );
            repo.bisect().mark(&repo.head_hash()?, "bad")?;
            repo.bisect().mark(&repo.head_hash()?, "good")?;
            assert_eq!(found(&repo)?, ["c3"]);
            let bisect = under_way(&repo)?;
            let first = repo.commit_named("main~5")?;
            assert_eq!(bisect.commit_to_look_at(), Some(first.as_str()));

            repo.bisect().reset()?;
            assert_eq!(repo.bisect().current(&repo.refs()?)?, None);
            assert_eq!(repo.head()?, Head::Branch("main".into()));
        }
        Ok(())
    }

    #[test]
    fn gives_all_that_it_could_be_with_only_skipped_commits_left() -> Result<()> {
        let (_dir, repo) = scratch(&[])?;
        repo.bisect().start(None, Some(("main~4", "bad")))?;
        repo.bisect().mark("main~6", "good")?;
        repo.bisect().mark("main~5", "skip")?;
        assert_eq!(found(&repo)?, ["c4", "c3"]);
        assert_eq!(
            marks(&repo)?[4..],
            ["c4 New off HEAD", "c3 Skipped", "c2 Old", "c1"]
        );
        Ok(())
    }

    #[test]
    fn uses_the_terms_chosen_and_leaves_no_bisect_that_failed_to_start() -> Result<()> {
        let (_dir, repo) = scratch(&[])?;
        let terms = |old: &str, new: &str| BisectTerms {
            old: old.into(),
            new: new.into(),
        };
        assert!(
            repo.bisect()
                .start(Some(&terms("same", "same")), None)
                .is_err()
        );
        assert_eq!(repo.bisect().current(&repo.refs()?)?, None);

        let speed = terms("fast-enough", "slow");
        repo.bisect().start(Some(&speed), None)?;
        assert_eq!(under_way(&repo)?.terms, speed);
        repo.bisect().mark("main", "slow")?;
        repo.bisect().mark("main~2", "fast-enough")?;
        assert_eq!(
            marks(&repo)?[..3],
            ["c8 New off HEAD", "c7 Current", "c6 Old"]
        );
        Ok(())
    }

    #[test]
    fn says_when_the_commit_to_test_could_not_be_checked_out() -> Result<()> {
        let (dir, repo) = scratch(&[])?;
        repo.bisect().start(None, Some(("main", "bad")))?;
        std::fs::write(dir.path().join("file"), "changed")?;
        assert!(repo.bisect().mark("main~7", "good").is_err());
        let to_test = |checked_out| -> Result<BisectState> {
            let commit = repo.commit_named("main~4")?;
            Ok(BisectState::Testing {
                commit,
                checked_out,
            })
        };
        assert_eq!(under_way(&repo)?.state, to_test(false)?);
        git(dir.path(), &["checkout", "-q", "--force", "main~4"])?;
        assert_eq!(under_way(&repo)?.state, to_test(true)?);
        Ok(())
    }

    #[test]
    fn gives_up_when_the_change_was_there_before() -> Result<()> {
        let (dir, repo) = scratch(&[])?;
        git(dir.path(), &["checkout", "-q", "-b", "fixed", "main~4"])?;
        commit(dir.path(), [9])?;
        repo.bisect().start(None, Some(("main", "bad")))?;
        repo.bisect().mark("fixed", "good")?;
        let base = repo.commit_named("main~4")?;
        let bisect = under_way(&repo)?;
        assert_eq!(bisect.commit_to_look_at(), Some(base.as_str()));
        // `fixed`, checked out before, doesn't have them.
        assert_eq!(bisect.log_from, Some(repo.commit_named("main")?));

        let refused = repo.bisect().mark(&base, "bad").unwrap_err().to_string();
        assert!(refused.contains("is bad"), "{refused}");
        assert_eq!(under_way(&repo)?.state, BisectState::Stuck);
        Ok(())
    }

    #[test]
    fn tests_where_branches_split_before_it_says_what_it_found() -> Result<()> {
        let (dir, repo) = scratch(&[])?;
        git(dir.path(), &["checkout", "-q", "-b", "fixed", "main~1"])?;
        commit(dir.path(), [9])?;
        repo.bisect().start(None, Some(("main", "bad")))?;
        repo.bisect().mark("fixed", "good")?;
        let base = repo.commit_named("main~1")?;
        assert_eq!(
            under_way(&repo)?.state,
            BisectState::Testing {
                commit: base.clone(),
                checked_out: true,
            }
        );
        repo.bisect().mark(&base, "good")?;
        assert_eq!(found(&repo)?, ["c8"]);
        Ok(())
    }

    #[test]
    fn finds_a_commit_by_marking_others_than_the_one_to_test() -> Result<()> {
        let (_dir, repo) = scratch(&[])?;
        repo.bisect().start(None, Some(("main", "bad")))?;
        repo.bisect().mark("main~7", "good")?;
        repo.bisect().mark("main~1", "good")?;
        assert_eq!(found(&repo)?, ["c8"]);
        Ok(())
    }

    #[test]
    fn bisects_a_worktree_without_the_others() -> Result<()> {
        let (dir, repo) = scratch(&[])?;
        let parent = tempfile::tempdir()?;
        let path = parent.path().join("linked");
        repo.worktrees()
            .add(&path.to_string_lossy(), "main", Some("linked"))?;
        let linked = open_repo(&path)?;
        linked.bisect().start(None, Some(("main", "bad")))?;
        linked.bisect().mark("main~2", "good")?;
        assert_eq!(
            marks(&linked)?[..3],
            ["c8 New off HEAD", "c7 Current", "c6 Old"]
        );
        let main = open_repo(dir.path())?;
        assert_eq!(main.bisect().current(&main.refs()?)?, None);
        Ok(())
    }
}

//! What a pull request changed since an earlier head of it.

use anyhow::{Context as _, Result};
use bstr::ByteSlice;
use gix::ObjectId;
use gix::bstr;

use crate::sync::MergedTree;
use crate::{Commands, Credential, RepoHistory};

impl Commands {
    /// Fetches `since`, an earlier head of a pull request, from `remote` if it is missing, as after
    /// a force push.
    pub fn fetch_since(
        &self,
        remote: &str,
        since: &str,
        ask: impl FnMut(Credential) -> Option<String>,
    ) -> Result<()> {
        let commit = format!("{since}^{{commit}}");
        if (self.reading(["cat-file", "-e", &commit]).stdout()).is_ok() {
            return Ok(());
        }
        self.fetch_commits(remote, [since], ask)
            .with_context(|| format!("couldn't fetch {since}, to show the changes since it"))
    }
}

impl RepoHistory<'_> {
    /// The commit to diff a pull request from, for its changes since its head was `since`.
    ///
    /// A pull request may have been rebased since, or have merged the branch it goes into, which is
    /// at `base`. Then the changes it had then are moved onto `merge_base`, where its own start now,
    /// so that what that brought or took away isn't in the diff. That needs git 2.40, and makes a
    /// commit that no ref keeps.
    pub fn diff_start(&self, base: &str, merge_base: &str, since: &str) -> Result<String> {
        let commands = self.repo.commands();
        let start = (commands.merge_base(base, since))
            .with_context(|| format!("found no commit that {base} and {since} come from"))?;
        if start == merge_base {
            return Ok(since.to_owned());
        }
        let start = format!("--merge-base={start}");
        let moved = commands.merge_tree(&[&start, merge_base, since])?;
        let tree = self.without_conflicts(&moved, since)?;
        // The same each time, for a diff from it to be known as the same one.
        let author = gix::actor::SignatureRef {
            name: "poorgit".into(),
            email: "poorgit".into(),
            time: "0 +0000",
        };
        let message = "An earlier head of a pull request, on its merge base\n";
        let parent = ObjectId::from_hex(merge_base.as_bytes())?;
        let commit = (self.repo.gix).new_commit_as(author, author, message, tree, [parent])?;
        Ok(commit.id.to_string())
    }

    /// The tree of `merged` with each file that conflicts as it is in `since`, or without it if it
    /// isn't there.
    fn without_conflicts(&self, merged: &MergedTree, since: &str) -> Result<ObjectId> {
        let since = self.repo.find_commit(since)?.tree()?;
        let mut tree = (self.repo.gix).edit_tree(ObjectId::from_hex(merged.hash.as_bytes())?)?;
        for path in &merged.conflicts {
            let entry = since.lookup_entry(path.split_str("/"))?;
            match entry.filter(|entry| !entry.mode().is_tree()) {
                Some(entry) => {
                    tree.upsert(path.as_bstr(), entry.mode().kind(), entry.object_id())?
                }
                None => tree.remove(path.as_bstr())?,
            };
        }
        Ok(tree.write()?.detach())
    }
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;
    use crate::CommitStatus;
    use crate::test_support::{git, git_program, open_repo};

    struct PullRequest(tempfile::TempDir);

    impl PullRequest {
        /// Files of ten lines on main, and a branch to commit to.
        fn new() -> Result<Self> {
            let it = Self(tempfile::tempdir()?);
            it.git(&["init", "-q", "-b", "main"])?;
            it.commit(&["a", "b", "c", "old"].map(|path| (path, "")))?;
            it.git(&["switch", "-q", "-c", "topic"])?;
            Ok(it)
        }

        /// Commits files with `text` as their first line, and gives the commit.
        fn commit(&self, files: &[(&str, &str)]) -> Result<String> {
            for (path, text) in files {
                self.write(path, &[(1, text)])?;
            }
            self.commit_all()
        }

        fn write(&self, path: &str, texts: &[(usize, &str)]) -> Result<()> {
            let lines = (1..=10).map(|number| {
                let text = texts.iter().find(|(line, _)| *line == number);
                format!("{path} {number}{}\n", text.map_or("", |(_, text)| text))
            });
            Ok(std::fs::write(
                self.0.path().join(path),
                lines.collect::<String>(),
            )?)
        }

        fn git(&self, args: &[&str]) -> Result<String> {
            Ok(git(self.0.path(), args)?.trim().to_owned())
        }

        fn commit_all(&self) -> Result<String> {
            self.git(&["add", "-A"])?;
            self.git(&["commit", "-q", "-m", "change"])?;
            self.git(&["rev-parse", "HEAD"])
        }

        /// The lines changed since `since`.
        fn changes_since(&self, since: &str) -> Result<Vec<String>> {
            let repo = open_repo(self.0.path())?;
            let head = self.git(&["rev-parse", "HEAD"])?;
            let base = self.git(&["merge-base", "main", "HEAD"])?;
            let since =
                repo.history()
                    .diff_start(&self.git(&["rev-parse", "main"])?, &base, since)?;
            let args = ["diff", "-U0", "--no-renames", &since, &head];
            let diff = git_program().reading(self.0.path(), args).stdout()?;
            let lines = diff.lines().filter(|line| {
                (line.starts_with(b"+") || line.starts_with(b"-"))
                    && !line.starts_with(b"+++")
                    && !line.starts_with(b"---")
            });
            Ok(lines.map(|line| line.to_str_lossy().into_owned()).collect())
        }
    }

    #[test]
    fn starts_from_the_earlier_head_if_the_pull_request_has_not_moved() -> Result<()> {
        let it = PullRequest::new()?;
        let first = it.commit(&[("a", " one"), ("b", " one")])?;
        it.commit(&[("a", " two")])?;
        assert_eq!(it.changes_since(&first)?, ["-a 1 one", "+a 1 two"]);
        let base = it.git(&["rev-parse", "main"])?;
        let start = open_repo(it.0.path())?
            .history()
            .diff_start(&base, &base, &first)?;
        assert_eq!(start, first);
        Ok(())
    }

    #[test]
    fn leaves_out_what_the_branch_it_goes_into_brought() -> Result<()> {
        for rebases in [false, true] {
            let it = PullRequest::new()?;
            let since = it.commit(&[("a", " one")])?;
            it.git(&["switch", "-q", "main"])?;
            it.write("a", &[(10, " main")])?;
            it.write("b", &[(10, " main")])?;
            it.commit_all()?;
            it.git(&["switch", "-q", "topic"])?;
            let bring = if rebases { "rebase" } else { "merge" };
            it.git(&[bring, "-q", "main"])?;
            assert_eq!(it.changes_since(&since)?, [""; 0], "{bring}");
            it.write("a", &[(1, " two"), (10, " main")])?;
            it.commit_all()?;
            assert_eq!(
                it.changes_since(&since)?,
                ["-a 1 one", "+a 1 two"],
                "{bring}"
            );
        }
        Ok(())
    }

    #[test]
    fn shows_a_file_since_the_earlier_head_where_moving_it_conflicts() -> Result<()> {
        let it = PullRequest::new()?;
        let since = it.commit(&[("a", " one"), ("b", " one")])?;
        it.git(&["switch", "-q", "main"])?;
        it.commit(&[("a", " main")])?;
        it.git(&["switch", "-q", "-C", "topic"])?;
        it.commit(&[("a", " both"), ("b", " one")])?;
        assert_eq!(it.changes_since(&since)?, ["-a 1 one", "+a 1 both"]);
        Ok(())
    }

    #[test]
    fn leaves_out_what_a_rebase_onto_an_older_commit_took_away() -> Result<()> {
        let it = PullRequest::new()?;
        it.git(&["switch", "-q", "main"])?;
        it.commit(&[("b", " main")])?;
        it.git(&["switch", "-q", "-C", "topic"])?;
        let since = it.commit(&[("a", " one")])?;
        it.git(&["rebase", "-q", "--onto", "main~", "main"])?;
        assert_eq!(it.changes_since(&since)?, [""; 0]);
        it.commit(&[("a", " two")])?;
        assert_eq!(it.changes_since(&since)?, ["-a 1 one", "+a 1 two"]);
        Ok(())
    }

    #[test]
    fn makes_the_same_commit_each_time() -> Result<()> {
        let it = PullRequest::new()?;
        let since = it.commit(&[("a", " one")])?;
        it.git(&["switch", "-q", "main"])?;
        let base = it.commit(&[("b", " main")])?;
        let repo = open_repo(it.0.path())?;
        let moved = repo.history().diff_start(&base, &base, &since)?;
        assert_ne!(moved, since);
        assert_eq!(repo.history().diff_start(&base, &base, &since)?, moved);
        Ok(())
    }

    #[test]
    fn fetches_a_head_that_was_replaced() -> Result<()> {
        let author = PullRequest::new()?;
        author.git(&["config", "uploadpack.allowAnySHA1InWant", "true"])?;
        let replaced = author.commit(&[("a", " one")])?;
        author.git(&["reset", "-q", "--hard", "main"])?;
        let reviewer = tempfile::tempdir()?;
        let url = author.0.path().display().to_string();
        git(reviewer.path(), &["init", "-q"])?;
        git(reviewer.path(), &["remote", "add", "origin", &url])?;
        let commands = open_repo(reviewer.path())?.commands();
        assert!(
            commands
                .fetch_since("missing", &replaced, |_| None)
                .is_err()
        );
        commands.fetch_since("origin", &replaced, |_| None)?;
        commands.fetch_since("missing", &replaced, |_| None)?;
        Ok(())
    }

    #[test]
    fn lists_the_commits_of_a_pull_request() -> Result<()> {
        let it = PullRequest::new()?;
        let first = it.commit(&[("a", " one")])?;
        it.git(&["switch", "-q", "main"])?;
        it.commit(&[("b", " main")])?;
        it.git(&["switch", "-q", "topic"])?;
        it.git(&["merge", "-q", "-m", "Merge main", "main"])?;
        let repo = open_repo(it.0.path())?;
        let head = it.git(&["rev-parse", "HEAD"])?;
        let commits = repo.history().commits_since(
            &repo.refs()?,
            &it.git(&["rev-parse", "main"])?,
            &head,
            &["main".to_owned()],
        )?;
        let listed: Vec<_> = (commits.into_iter())
            .map(|commit| (commit.hash, commit.subject, commit.status))
            .collect();
        assert_eq!(
            listed,
            [
                (head, "Merge main".into(), CommitStatus::Pushed),
                (first, "change".into(), CommitStatus::Pushed)
            ]
        );
        Ok(())
    }
}

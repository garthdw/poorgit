//! Which commit the uncommitted changes belong to, to fix it up with them, as lazygit's
//! `HandleFindBaseCommitForFixupPress` finds it: the one that last changed the lines they change.

use std::collections::{BTreeMap, HashMap, HashSet};

use anyhow::{Context as _, Result, bail};
use gix::bstr::{BStr, BString, ByteSlice};

use crate::{Commit, CommitStatus, Refs, RepoHistory, short_hash};

/// The commit that the changes looked at belong to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FixupBase {
    pub hash: String,
    /// Whether they are those staged, rather than every change as none is.
    pub is_staged: bool,
    /// Whether some only add lines, which don't tell which commit they belong to, while others
    /// do.
    pub has_additions: bool,
}

/// A change to the lines of a file, by its version in `HEAD`.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Hunk {
    path: BString,
    /// The first line taken out, or the one that lines are added after, from 1.
    start: usize,
    /// How many lines are taken out.
    removed: usize,
}

impl RepoHistory<'_> {
    /// The one commit of the checked-out branch, and not of `main_branches`, that the staged
    /// changes belong to, or all changes to tracked files where none is staged.
    pub fn fixup_base(&self, refs: &Refs, main_branches: &[String]) -> Result<FixupBase> {
        let diff = |staged: &[&str]| {
            let args = [
                "diff-index",
                "--patch",
                "--unified=0",
                "--no-color",
                "--no-ext-diff",
                "--no-textconv",
                "--no-renames",
                "--ignore-submodules=all",
            ];
            self.repo
                .reading([&args, staged, &["HEAD", "--"]].concat())
                .stdout()
        };
        let mut hunks = parse_hunks(&diff(&["--cached"])?)?;
        let is_staged = !hunks.is_empty();
        if !is_staged {
            hunks = parse_hunks(&diff(&[])?)?;
        }
        if hunks.is_empty() {
            bail!("No changed files");
        }
        let commits = self.commits(refs, usize::MAX, main_branches)?;
        let (removing, adding): (Vec<Hunk>, Vec<Hunk>) =
            hunks.into_iter().partition(|hunk| hunk.removed > 0);
        let has_additions = !removing.is_empty() && !adding.is_empty();
        let changed = if removing.is_empty() {
            self.commits_around(&adding, &commits)?
        } else {
            self.commits_of_removed(&removing)?
        };
        if changed.is_empty() {
            bail!("No base commits found");
        }
        let found: Vec<&Commit> = commits
            .iter()
            .filter(|commit| {
                commit.status != CommitStatus::Merged && changed.contains(&commit.hash)
            })
            .collect();
        match without_fixups_of_last(found).as_slice() {
            [] => bail!("The base commit for this change is already on the main branch"),
            [commit] => Ok(FixupBase {
                hash: commit.hash.clone(),
                is_staged,
                has_additions,
            }),
            several => {
                let advice = if is_staged {
                    "Try staging fewer changes at once"
                } else {
                    "Try staging some of the changes"
                };
                let listed: Vec<String> = several
                    .iter()
                    .map(|commit| format!("{} {}", short_hash(&commit.hash), commit.subject))
                    .collect();
                bail!(
                    "Multiple base commits found. ({advice})\n\n{}",
                    listed.join("\n")
                )
            }
        }
    }

    /// The commits that last changed the lines that `hunks` take out.
    fn commits_of_removed(&self, hunks: &[Hunk]) -> Result<HashSet<String>> {
        let mut lines: BTreeMap<&BStr, Vec<(usize, usize)>> = BTreeMap::new();
        for hunk in hunks {
            let ranges = lines.entry(hunk.path.as_bstr()).or_default();
            ranges.push((hunk.start, hunk.removed));
        }
        let mut commits = HashSet::new();
        for (path, ranges) in lines {
            commits.extend(self.blame(path, &ranges)?.into_values());
        }
        Ok(commits)
    }

    /// The commits that last changed the lines around each of `hunks`, which only add lines: the
    /// newer of the two by `commits`, as the lines can't belong to one made before either.
    fn commits_around(&self, hunks: &[Hunk], commits: &[Commit]) -> Result<HashSet<String>> {
        let places: HashMap<&str, usize> = commits
            .iter()
            .enumerate()
            .map(|(place, commit)| (commit.hash.as_str(), place))
            .collect();
        let mut newest = HashSet::new();
        for hunk in hunks {
            // The added lines are all that there is of a new file, or of one that was empty.
            if hunk.start == 0 && self.is_empty_in_head(hunk.path.as_bstr())? {
                continue;
            }
            // git leaves out the line after the last, but fails for a range that starts there.
            let around = match hunk.start {
                0 => (1, 1),
                before => (before, 2),
            };
            let blamed = self.blame(hunk.path.as_bstr(), &[around])?;
            newest.extend(
                (blamed.into_values())
                    .min_by_key(|hash| places.get(hash.as_str()).copied().unwrap_or(usize::MAX)),
            );
        }
        Ok(newest)
    }

    fn is_empty_in_head(&self, path: &BStr) -> Result<bool> {
        let entry = (self.repo.gix.head_tree()?)
            .lookup_entry(path.split_str("/"))
            .with_context(|| format!("couldn't find {path} in HEAD"))?;
        Ok(match entry {
            Some(entry) => entry.object()?.data.is_empty(),
            None => true,
        })
    }

    /// The commit that last changed each line of the file at `path` in `HEAD` that is in `ranges`,
    /// each a first line and a count.
    fn blame(&self, path: &BStr, ranges: &[(usize, usize)]) -> Result<BTreeMap<usize, String>> {
        let ranges = (ranges.iter()).map(|(start, count)| format!("-L{start},+{count}"));
        let mut args: Vec<std::ffi::OsString> = vec!["blame".into(), "--porcelain".into()];
        args.extend(ranges.map(Into::into));
        args.extend(["HEAD".into(), "--".into()]);
        args.push(gix::path::from_bstr(path)?.into_owned().into());
        Ok(parse_blame(&self.repo.reading(&args).stdout()?))
    }
}

/// The line numbers of a blame's lines and the commits that last changed them. Each has a line
/// `<hash> <line in that commit> <line>`, perhaps with a count, others naming details of the
/// commit, and its text after a tab.
fn parse_blame(blame: &[u8]) -> BTreeMap<usize, String> {
    blame
        .lines()
        .filter_map(|line| {
            let mut words = line.to_str().ok()?.split(' ');
            let hash = words.next()?;
            let is_hash = hash.len() >= 40 && hash.bytes().all(|byte| byte.is_ascii_hexdigit());
            let line = words.nth(1)?.parse().ok()?;
            is_hash.then(|| (line, hash.to_owned()))
        })
        .collect()
}

/// The hunks of a diff without context, leaving out binary files, which have none.
fn parse_hunks(diff: &[u8]) -> Result<Vec<Hunk>> {
    let mut hunks = Vec::new();
    let mut path = BString::default();
    let mut lines = diff.lines();
    while let Some(line) = lines.next() {
        // Of a new file this is `/dev/null`, which then has the path that it gets.
        if let Some(old) = line.strip_prefix(b"--- ")
            && let Some(old) = file_path(old, b"a/")?
        {
            path = old;
        } else if let Some(new) = line.strip_prefix(b"+++ ")
            && let Some(new) = file_path(new, b"b/")?
        {
            path = new;
        } else if let Some(header) = line.strip_prefix(b"@@ -") {
            let (old, new) = header
                .to_str()?
                .split_once(" @@")
                .and_then(|(ranges, _)| ranges.split_once(" +"))
                .with_context(|| format!("couldn't read the hunk {}", line.as_bstr()))?;
            let (start, removed) = parse_range(old)?;
            let (_, added) = parse_range(new)?;
            hunks.push(Hunk {
                path: path.clone(),
                start,
                removed,
            });
            // Its lines may look like the headers.
            let mut left = removed + added;
            while left > 0 {
                let line = lines.next().context("the diff ends within a hunk")?;
                left -= usize::from(!line.starts_with(b"\\"));
            }
        }
    }
    Ok(hunks)
}

/// The path that a line naming a file of a diff has after `prefix`, or `None` for `/dev/null`.
fn file_path(named: &[u8], prefix: &[u8]) -> Result<Option<BString>> {
    // git ends a path with spaces with a tab.
    let named = named.strip_suffix(b"\t").unwrap_or(named).as_bstr();
    let unquoted = if named.starts_with(b"\"") {
        gix::quote::ansi_c::undo(named)?.0
    } else {
        named.into()
    };
    Ok(unquoted.strip_prefix(prefix).map(Into::into))
}

/// The first line and the count of `<line>[,<count>]`.
fn parse_range(range: &str) -> Result<(usize, usize)> {
    let (start, count) = range.split_once(',').unwrap_or((range, "1"));
    Ok((start.parse()?, count.parse()?))
}

/// `commits`, newest first, without those that fix up the last, unless it is a fixup itself.
fn without_fixups_of_last(mut commits: Vec<&Commit>) -> Vec<&Commit> {
    if let Some(last) = commits.last().map(|commit| commit.subject.as_str())
        && fixed_up_subject(last).is_none()
    {
        commits.retain(|commit| fixed_up_subject(&commit.subject) != Some(last));
    }
    commits
}

/// The subject of the commit that one with `subject` fixes up, if it does.
fn fixed_up_subject(subject: &str) -> Option<&str> {
    let rest = ["fixup! ", "squash! ", "amend! "]
        .iter()
        .find_map(|prefix| subject.strip_prefix(prefix))?;
    Some(fixed_up_subject(rest).unwrap_or(rest))
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use pretty_assertions::assert_eq;

    use super::*;
    use crate::test_support::{git, open_repo};

    #[test]
    fn reads_the_hunks_of_a_diff() -> Result<()> {
        let diff = concat!(
            "diff --git a/one b/one\n--- a/one\n+++ b/one\n",
            "@@ -3,2 +3 @@ fn main\n--- a/two\n-b\n+c\n",
            "@@ -9,0 +9,2 @@\n+++ b/three\n+d\n\\ No newline at end of file\n",
            "diff --git a/a b b/a b\n--- a/a b\t\n+++ b/a b\t\n@@ -1 +0,0 @@\n-a\n",
            "diff --git \"a/caf\\303\\251\" \"b/caf\\303\\251\"\nnew file mode 100644\n",
            "--- /dev/null\n+++ \"b/caf\\303\\251\"\n@@ -0,0 +1 @@\n+a\n",
        );
        let hunk = |path: &str, start, removed| Hunk {
            path: path.into(),
            start,
            removed,
        };
        assert_eq!(
            parse_hunks(diff.as_bytes())?,
            [
                hunk("one", 3, 2),
                hunk("one", 9, 0),
                hunk("a b", 1, 1),
                hunk("café", 0, 0),
            ]
        );
        Ok(())
    }

    /// lazygit's `TestIsFixupCommit`.
    #[test]
    fn knows_a_fixup_by_its_subject() {
        for (subject, fixed_up) in [
            ("Bla", None),
            ("fixup Bla", None),
            ("fixup! Bla", Some("Bla")),
            ("fixup! fixup! Bla", Some("Bla")),
            ("amend! squash! Bla", Some("Bla")),
        ] {
            assert_eq!(fixed_up_subject(subject), fixed_up, "{subject}");
        }
    }

    /// `main` with a file of nine lines, and on `topic`, lines 2 and 5 changed by a commit each.
    fn repo() -> Result<tempfile::TempDir> {
        let dir = tempfile::tempdir()?;
        let path = dir.path();
        git(path, &["init", "-q", "-b", "main"])?;
        write(path, &["1", "2", "3", "4", "5", "6", "7", "8", "9"])?;
        git(path, &["add", "."])?;
        git(path, &["commit", "-q", "-m", "base"])?;
        git(path, &["checkout", "-q", "-b", "topic"])?;
        write(path, &["1", "two", "3", "4", "5", "6", "7", "8", "9"])?;
        git(path, &["commit", "-q", "-am", "two"])?;
        write(path, &["1", "two", "3", "4", "five", "6", "7", "8", "9"])?;
        git(path, &["commit", "-q", "-am", "five"])?;
        Ok(dir)
    }

    fn write(path: &Path, lines: &[&str]) -> Result<()> {
        Ok(std::fs::write(
            path.join("a file"),
            lines.join("\n") + "\n",
        )?)
    }

    /// The subject of the base found, with whether it is for what is staged and whether lines are
    /// added elsewhere, or why there is none.
    fn found(path: &Path) -> Result<Result<(String, bool, bool), String>> {
        let repo = open_repo(path)?;
        Ok(
            match repo.history().fixup_base(&repo.refs()?, &["main".into()]) {
                Ok(base) => {
                    let subject = git(path, &["show", "-s", "--format=%s", &base.hash])?;
                    Ok((
                        subject.trim().to_owned(),
                        base.is_staged,
                        base.has_additions,
                    ))
                }
                Err(error) => Err(format!("{error:#}")),
            },
        )
    }

    #[test]
    fn finds_the_commit_that_changed_the_lines_last() -> Result<()> {
        let dir = repo()?;
        let path = dir.path();
        assert_eq!(found(path)?, Err("No changed files".into()));

        write(path, &["1", "2!", "3", "4", "five", "6", "7", "8", "9"])?;
        assert_eq!(found(path)?, Ok(("two".into(), false, false)));
        git(path, &["add", "."])?;
        write(path, &["1", "2!", "3", "4", "5!", "6", "7", "8", "9"])?;
        assert_eq!(found(path)?, Ok(("two".into(), true, false)), "as staged");

        git(path, &["reset", "-q"])?;
        let several = found(path)?.unwrap_err();
        assert!(
            several
                .starts_with("Multiple base commits found. (Try staging some of the changes)\n\n")
                && several
                    .lines()
                    .skip(2)
                    .map(|line| &line[9..])
                    .eq(["five", "two"]),
            "{several}"
        );

        write(path, &["1", "two", "3", "4", "five", "6", "7", "8", "9!"])?;
        let merged = "The base commit for this change is already on the main branch";
        assert_eq!(found(path)?, Err(merged.into()));
        Ok(())
    }

    #[test]
    fn finds_the_newer_commit_around_added_lines() -> Result<()> {
        let dir = repo()?;
        let path = dir.path();
        write(
            path,
            &["1", "two", "+", "3", "4", "five", "6", "7", "8", "9"],
        )?;
        assert_eq!(found(path)?, Ok(("two".into(), false, false)));
        write(
            path,
            &["1", "two", "3", "4", "+", "five", "6", "7", "8", "9"],
        )?;
        assert_eq!(found(path)?, Ok(("five".into(), false, false)));
        write(
            path,
            &["1", "2!", "3", "4", "five", "6", "7", "8", "9", "+"],
        )?;
        assert_eq!(found(path)?, Ok(("two".into(), false, true)));

        let merged = "The base commit for this change is already on the main branch";
        write(
            path,
            &["1", "two", "3", "4", "five", "6", "7", "8", "9", "+"],
        )?;
        assert_eq!(found(path)?, Err(merged.into()), "after the last line");
        write(
            path,
            &["+", "1", "two", "3", "4", "five", "6", "7", "8", "9"],
        )?;
        assert_eq!(found(path)?, Err(merged.into()), "before the first line");

        git(path, &["checkout", "-q", "."])?;
        std::fs::write(path.join("new"), "new\n")?;
        git(path, &["add", "new"])?;
        assert_eq!(found(path)?, Err("No base commits found".into()));
        Ok(())
    }

    #[test]
    fn passes_over_the_fixups_of_the_commit_found() -> Result<()> {
        let dir = repo()?;
        let path = dir.path();
        write(path, &["1", "two", "3!", "4", "five", "6", "7", "8", "9"])?;
        git(path, &["commit", "-q", "-am", "fixup! two"])?;
        write(path, &["1", "2?", "3?", "4", "five", "6", "7", "8", "9"])?;
        assert_eq!(found(path)?, Ok(("two".into(), false, false)));
        write(path, &["1", "two", "3?", "4", "five", "6", "7", "8", "9"])?;
        assert_eq!(found(path)?, Ok(("fixup! two".into(), false, false)));
        Ok(())
    }
}

//! What a commit has become since it was amended, or was before that was undone, so that a
//! frontend can go on showing it.
//!
//! Only git's own record of it is followed: commits that look alike may be others.

use std::collections::BTreeMap;

use poorgit_diff::CustomPatch;
use poorgit_git::bstr::{BStr, BString};
use poorgit_git::{Commit, Operation, ReflogEntry, amended_versions};

/// The one of commit `hash` and what it was amended to or from, by `HEAD`'s `reflog`, that is
/// among `commits`.
pub fn version_among(commits: &[Commit], reflog: &[ReflogEntry], hash: &str) -> Option<String> {
    let mut versions = amended_versions(reflog, hash)
        .into_iter()
        .filter(|version| commits.iter().any(|commit| commit.hash == *version));
    let version = versions.next()?;
    versions.next().is_none().then(|| version.to_owned())
}

/// Where the commit marked as the base of the next rebase is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MarkedBase {
    /// Where it was, or it may come back there once the rebase under way is aborted.
    Stays,
    Became(String),
    /// Not among the commits, of which there may be more than are read, for
    /// `Command::CheckMarkedBase` to look through.
    NotListed,
}

/// Where the commit `marked` is among `commits`, with `operation` under way.
pub fn marked_base(
    commits: &[Commit],
    reflog: &[ReflogEntry],
    operation: Option<Operation>,
    marked: &str,
) -> MarkedBase {
    // Aborting a rebase brings back the commits it has rewritten.
    if operation.is_some() || commits.iter().any(|commit| commit.hash == marked) {
        return MarkedBase::Stays;
    }
    version_among(commits, reflog, marked).map_or(MarkedBase::NotListed, MarkedBase::Became)
}

/// Whether `patch`, of a commit that changed its files as `before` has them (`CommitChanges`'
/// `versions`), is still of the same changes now that the commit makes those of `after`.
pub fn patch_holds(
    patch: &CustomPatch,
    before: &BTreeMap<BString, String>,
    after: &BTreeMap<BString, String>,
) -> bool {
    patch.files().all(|path| {
        let path: &BStr = path.into();
        after.contains_key(path) && after.get(path) == before.get(path)
    })
}

#[cfg(test)]
mod tests {
    use poorgit_git::CommitStatus;
    use pretty_assertions::assert_eq;

    use super::*;

    fn commits(hashes: &[&str]) -> Vec<Commit> {
        let commits = hashes.iter().map(|&hash| Commit {
            hash: hash.into(),
            subject: String::new(),
            author_name: String::new(),
            author_email: String::new(),
            timestamp: 0,
            parents: Vec::new(),
            tags: Vec::new(),
            status: CommitStatus::Unpushed,
            action: None,
        });
        commits.collect()
    }

    fn amended(from: &str, to: &str) -> ReflogEntry {
        ReflogEntry {
            hash: to.into(),
            timestamp: 0,
            message: String::new(),
            amends: Some(from.into()),
        }
    }

    #[test]
    fn finds_the_version_of_a_commit_that_is_listed() {
        let reflog = [amended("second", "third"), amended("first", "second")];
        let among = |listed: &[&str], hash| version_among(&commits(listed), &reflog, hash);
        assert_eq!(among(&["third"], "first").as_deref(), Some("third"));
        assert_eq!(among(&["first"], "third").as_deref(), Some("first"));
        assert_eq!(among(&["third"], "third").as_deref(), Some("third"));
        assert_eq!(among(&["other"], "first"), None);
        assert_eq!(among(&["second", "third"], "first"), None, "either");
    }

    #[test]
    fn follows_the_marked_base() {
        let reflog = [amended("old", "new")];
        let marked =
            |listed: &[&str], operation| marked_base(&commits(listed), &reflog, operation, "old");
        assert_eq!(marked(&["old"], None), MarkedBase::Stays);
        assert_eq!(marked(&["new"], None), MarkedBase::Became("new".into()));
        assert_eq!(marked(&["other"], None), MarkedBase::NotListed);
        let rebasing = Some(Operation::Rebase);
        assert_eq!(marked(&["new"], rebasing), MarkedBase::Stays);
    }

    #[test]
    fn keeps_a_patch_of_the_same_changes() {
        let versions = |files: &[(&str, &str)]| {
            let files = files.iter();
            files
                .map(|&(path, version)| (path.into(), version.into()))
                .collect::<BTreeMap<BString, String>>()
        };
        let mut patch = CustomPatch::new("old".into(), true);
        patch.set_file("a", true);
        let before = versions(&[("a", "1"), ("b", "1")]);
        let holds = |after: &[(&str, &str)]| patch_holds(&patch, &before, &versions(after));
        assert!(holds(&[("a", "1"), ("b", "2")]), "only another changed");
        assert!(!holds(&[("a", "2"), ("b", "1")]));
        assert!(!holds(&[("b", "1")]), "no longer changed");
    }
}

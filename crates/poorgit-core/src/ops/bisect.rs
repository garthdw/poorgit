//! Bisecting: starting to, telling git which commits have the change, and ending it.

use anyhow::Result;
use poorgit_git::{Bisect, BisectTerms, Repo};

/// Git's default terms for starting a bisect without custom terms.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DefaultBisectTerm {
    Bad,
    Good,
}

impl DefaultBisectTerm {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Bad => "bad",
            Self::Good => "good",
        }
    }
}

/// A step of a bisect. A `revision` is a commit's hash or a full ref name, and a `term` one of
/// the bisect's `BisectTerms`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BisectOp {
    /// Starts one by saying that `revision` is `term`, one of git's own terms.
    Start {
        revision: String,
        term: DefaultBisectTerm,
    },
    /// Starts one that calls commits by these, with none marked yet.
    StartWithTerms(BisectTerms),
    Mark {
        revision: String,
        term: String,
    },
    /// Says that this revision can't be tested.
    Skip(String),
    /// Ends it, checking out what was before.
    Reset,
}

impl BisectOp {
    /// The action `self` is for, as lazygit's command log words it.
    pub fn action(&self) -> &'static str {
        match self {
            Self::Start { .. } | Self::StartWithTerms(_) => "Start bisect",
            Self::Mark { .. } => "Bisect mark",
            Self::Skip(_) => "Bisect skip",
            Self::Reset => "Reset bisect",
        }
    }
}

/// Does `op`, and gives the bisect under way after it.
pub fn bisect(repo: &Repo, op: &BisectOp) -> Result<Option<Bisect>> {
    match op {
        BisectOp::Start { revision, term } => {
            repo.bisect().start(None, Some((revision, term.as_str())))
        }
        BisectOp::StartWithTerms(terms) => repo.bisect().start(Some(terms), None),
        BisectOp::Mark { revision, term } => repo.bisect().mark(revision, term),
        BisectOp::Skip(revision) => repo.bisect().mark(revision, "skip"),
        BisectOp::Reset => repo.bisect().reset(),
    }?;
    repo.bisect().current(&repo.refs()?)
}

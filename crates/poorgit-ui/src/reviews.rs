//! The open pull requests to review, and the commits their diffs are between
//! (`docs/contributing/internals/pull-requests.md`).

use std::collections::HashMap;

use poorgit_hosting::review::Reviewable;

use crate::list::Listed;

/// The open pull requests, and the remote they go into.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Loaded {
    pub remote: String,
    pub pull_requests: Vec<Reviewable>,
}

/// The tips of a pull request's branches, and the remote to fetch them from.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Commits {
    pub remote: String,
    pub base: String,
    pub head: String,
}

#[derive(Debug, Default)]
pub struct Reviews {
    pub list: Listed<Reviewable>,
    remote: String,
    loading: bool,
    /// Where the diff of each pull request selected so far starts, or why that can't be found.
    merge_bases: HashMap<Commits, Result<String, String>>,
    /// Only one is fetched at a time, so that moving through the list fetches just the ones
    /// stopped at.
    fetching: Option<Commits>,
}

impl Reviews {
    /// Whether to load the pull requests now, unless they are being loaded already.
    pub fn start_loading(&mut self) -> bool {
        !std::mem::replace(&mut self.loading, true)
    }

    /// Whether the list has nothing to show yet, rather than nothing to review.
    pub fn awaits_list(&self) -> bool {
        self.loading && self.list.items.is_empty()
    }

    /// Takes the pull requests loaded, for a view `height` rows tall, or none if they couldn't
    /// be.
    pub fn loaded(&mut self, loaded: Option<Loaded>, height: usize) {
        self.loading = false;
        self.merge_bases.retain(|_, merge_base| merge_base.is_ok());
        if let Some(loaded) = loaded {
            self.remote = loaded.remote;
            self.list
                .set_keeping(loaded.pull_requests, height, |it| it.pull_request.number);
        }
    }

    fn selected_commits(&self) -> Option<Commits> {
        let selected = self.list.selected()?;
        Some(Commits {
            remote: self.remote.clone(),
            base: selected.base.clone(),
            head: selected.head.clone(),
        })
    }

    /// Where the selected pull request's diff starts, or why that can't be found: none until it
    /// is fetched.
    pub fn selected_merge_base(&self) -> Option<&Result<String, String>> {
        self.merge_bases.get(&self.selected_commits()?)
    }

    /// The commits to fetch now, if the selected pull request's haven't been.
    pub fn start_fetching(&mut self) -> Option<Commits> {
        if self.fetching.is_some() || self.selected_merge_base().is_some() {
            return None;
        }
        self.fetching = self.selected_commits();
        self.fetching.clone()
    }

    pub fn fetched(&mut self, commits: Commits, merge_base: Result<String, String>) {
        self.fetching = None;
        self.merge_bases.insert(commits, merge_base);
    }
}

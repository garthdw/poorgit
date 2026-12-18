//! The open pull requests to review, and the commits their diffs are between
//! (`docs/contributing/internals/pull-requests.md`).

use std::collections::HashMap;

pub use poorgit_core::reviews::{
    Commits, Item, Loaded, Mark, code_of, items, place_name, place_of, rows_of,
    without_html_comments,
};
use poorgit_hosting::pull_request::{Reviewable, Thread, Threads};

use crate::list::Listed;

/// What the main pane shows of the pull request selected.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Tab {
    #[default]
    Description,
    Diff,
    Comments,
}

impl Tab {
    pub const ALL: [Tab; 3] = [Tab::Description, Tab::Diff, Tab::Comments];

    pub fn title(self) -> &'static str {
        match self {
            Tab::Description => "Description",
            Tab::Diff => "Diff",
            Tab::Comments => "Comments",
        }
    }
}

#[derive(Debug, Default)]
pub struct Reviews {
    pub list: Listed<Reviewable>,
    pub tab: Tab,
    /// The first row shown of a tab other than the diff, which scrolls in its pane.
    pub offset: usize,
    /// The index of the item selected in the comments tab.
    item: usize,
    /// The thread whose lines to go to once the diff has been read as far.
    pub going_to: Option<Thread>,
    /// The ID of the pull request that `tab` is of.
    tab_of: String,
    remote: String,
    /// What `asked` was as the pull requests being loaded were asked for.
    loading: Option<u64>,
    /// Where the diff of each pull request selected so far starts, or why that can't be found.
    merge_bases: HashMap<Commits, Result<String, String>>,
    /// Only one is fetched at a time, so that moving through the list fetches just the ones
    /// stopped at.
    fetching: Option<Commits>,
    /// The threads of each pull request selected so far, by its ID, or why they couldn't be
    /// loaded, and how often everything had been asked for again by the time they were, after
    /// which they are out of date.
    threads: HashMap<String, (u64, Result<Threads, String>)>,
    /// Counts the times everything was asked for.
    asked: u64,
    /// What `asked` was as the threads being loaded were asked for, one pull request's at a time.
    loading_threads: Option<u64>,
}

impl Reviews {
    /// Whether to load the pull requests now: if they are being loaded already, `loaded` says to
    /// do so again.
    pub fn start_loading(&mut self) -> bool {
        self.asked += 1;
        if self.loading.is_some() {
            return false;
        }
        self.loading = Some(self.asked);
        true
    }

    /// Whether the list has nothing to show yet, rather than nothing to review.
    pub fn awaits_list(&self) -> bool {
        self.loading.is_some() && self.list.items.is_empty()
    }

    /// Takes the pull requests loaded, for a view `height` rows tall, or none if they couldn't
    /// be, and says whether to load them again.
    pub fn loaded(&mut self, loaded: Option<Loaded>, height: usize) -> bool {
        let asked_since = self.loading.take().is_some_and(|asked| asked != self.asked);
        self.merge_bases.retain(|_, merge_base| merge_base.is_ok());
        if let Some(loaded) = loaded {
            self.remote = loaded.remote;
            self.list
                .set_keeping(loaded.pull_requests, height, |it| it.summary.number);
        }
        asked_since
    }

    pub fn show_tab(&mut self, tab: Tab) {
        self.tab = tab;
        self.offset = 0;
        self.going_to = None;
    }

    /// Goes back to the first tab if another pull request has been selected since.
    pub fn update_tab(&mut self) {
        if let Some(selected) = self.list.selected().filter(|it| it.id != self.tab_of) {
            self.tab_of = selected.id.clone();
            self.item = 0;
            self.show_tab(Tab::default());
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

    /// The pull request to load the threads of now, if the selected one's aren't up to date.
    pub fn start_loading_threads(&mut self) -> Option<Reviewable> {
        let selected = self.list.selected()?;
        let up_to_date = self
            .threads
            .get(&selected.id)
            .is_some_and(|(asked, _)| *asked == self.asked);
        if up_to_date || self.loading_threads.is_some() {
            return None;
        }
        self.loading_threads = Some(self.asked);
        Some(selected.clone())
    }

    /// Takes the threads of pull request `id`. The last ones stay if they couldn't be loaded.
    pub fn threads_loaded(&mut self, id: String, threads: Result<Threads, String>) {
        let asked = self.loading_threads.take().unwrap_or_default();
        match (threads, self.threads.get_mut(&id)) {
            (Err(_), Some((last, Ok(_)))) => *last = asked,
            (threads, _) => {
                self.threads.insert(id, (asked, threads));
            }
        }
    }

    /// The threads on the diff of `pull_request`, if those known are of the same commit.
    pub fn threads_of(&self, pull_request: &Reviewable) -> &[Thread] {
        match self.threads.get(&pull_request.id) {
            Some((_, Ok(threads))) if threads.head == pull_request.head => &threads.threads,
            _ => &[],
        }
    }

    fn selected_threads(&self) -> Option<&Result<Threads, String>> {
        let (_, threads) = self.threads.get(&self.list.selected()?.id)?;
        Some(threads)
    }

    /// What the comments tab lists, unless it is still to be loaded or couldn't be.
    pub fn items(&self) -> Option<Vec<Item<'_>>> {
        Some(items(self.selected_threads()?.as_ref().ok()?))
    }

    /// Why the comments tab has nothing to list, if it couldn't be loaded.
    pub fn items_error(&self) -> Option<&str> {
        self.selected_threads()?.as_ref().err().map(String::as_str)
    }

    /// The index of the item selected in the comments tab, which may have lost some since.
    pub fn item_index(&self) -> usize {
        let last = self
            .items()
            .map_or(0, |items| items.len().saturating_sub(1));
        self.item.min(last)
    }

    pub fn selected_item(&self) -> Option<Item<'_>> {
        self.items()?.get(self.item_index()).copied()
    }

    pub fn select_item(&mut self, index: usize) {
        self.item = index;
    }

    pub fn fetched(&mut self, commits: Commits, merge_base: Result<String, String>) {
        self.fetching = None;
        self.merge_bases.insert(commits, merge_base);
    }
}

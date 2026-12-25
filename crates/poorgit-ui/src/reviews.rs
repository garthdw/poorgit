//! The open pull requests to review, and the commits their diffs are between
//! (`docs/contributing/internals/pull-requests.md`).

use std::collections::{BTreeSet, HashMap};

pub use poorgit_core::reviews::{Commits, Loaded, Mark, rows_of};
use poorgit_core::{Command, DiffRange, FetchedCommits, Review, ReviewCommand};
use poorgit_filetree::{FileTree, Options};
use poorgit_git::File;
use poorgit_git::bstr::BString;
pub use poorgit_hosting::pull_request::{Item, can_stack, code_of, items, place_name};
use poorgit_hosting::pull_request::{Reviewable, Thread, Threads};

use crate::list::{ListState, Listed, rebuild_tree};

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

/// The files of a pull request, shown in place of the list.
#[derive(Debug)]
pub struct Files {
    /// The ID of the pull request they are of.
    of: String,
    /// They are kept once closed, with the directories collapsed.
    is_open: bool,
    pub tree: FileTree,
    pub list: ListState,
    listing: Option<DiffRange>,
}

impl Files {
    fn new(of: String, options: Options) -> Self {
        Self {
            of,
            is_open: true,
            tree: FileTree::new(options),
            list: ListState::default(),
            listing: None,
        }
    }

    /// Selects the next file that `review` has as yet to be viewed, from what is selected, in a
    /// view `height` rows tall. Says so if there is none.
    pub fn select_next_unviewed(
        &mut self,
        review: &Review,
        height: usize,
    ) -> Result<(), &'static str> {
        let rows = self.tree.rows();
        let selected = rows.get(self.list.selected).map(|row| row.node);
        let next = review.next_to_view(&self.tree, selected);
        self.select_file(next, height)
    }

    /// Selects the next file after `path` that `review` has as yet to be viewed. Says so if there
    /// is none.
    pub fn select_unviewed_after(
        &mut self,
        review: &Review,
        path: &str,
        height: usize,
    ) -> Result<(), &'static str> {
        let next = review.next_to_view(&self.tree, self.tree.node_at(path.into()));
        self.select_file(next, height)
    }

    fn select_file(&mut self, path: Option<BString>, height: usize) -> Result<(), &'static str> {
        let row = path
            .and_then(|path| self.tree.reveal(path.as_ref()))
            .ok_or("You have viewed every file")?;
        self.list.select_only(row, self.tree.rows().len(), height);
        Ok(())
    }
}

/// What is known of a pull request in the list.
#[derive(Debug)]
struct Known {
    review: Review,
    /// What `Reviews::asked` was as its threads were asked for last, once they are loaded: they are
    /// out of date once it has moved on.
    threads_asked: Option<u64>,
    /// Why its threads couldn't be loaded, if none ever were.
    threads_error: Option<String>,
}

impl Known {
    fn new(review: Review) -> Self {
        Self {
            review,
            threads_asked: None,
            threads_error: None,
        }
    }
}

#[derive(Debug, Default)]
pub struct Reviews {
    pub list: Listed<Reviewable>,
    pub tab: Tab,
    /// The first row shown of a tab other than the diff, which scrolls in its pane.
    pub offset: usize,
    /// Those of the pull request opened last.
    files: Option<Files>,
    /// The index of the item selected in the comments tab.
    item: usize,
    /// The thread whose lines to go to once the diff has been read as far.
    pub going_to: Option<Thread>,
    /// The ID of the pull request that `tab` is of.
    tab_of: String,
    /// What `asked` was as the pull requests being loaded were asked for.
    loading: Option<u64>,
    /// By ID, those of the list.
    known: HashMap<String, Known>,
    /// Whether a pull request's commits are being fetched, or its conflicts found: only one at a
    /// time, so that moving through the list fetches just the ones stopped at.
    is_fetching: bool,
    /// Counts the times everything was asked for.
    asked: u64,
    /// How many more times to load the list by itself for what the hosting service is still
    /// working out.
    rechecks: u8,
    /// The number of each pull request that went into the branch of one merged since, and that
    /// branch, until the hosting service has it go into another.
    retargeting: Vec<(u64, String)>,
    /// What `asked` was as the threads being loaded were asked for, one pull request's at a time.
    loading_threads: Option<u64>,
}

impl Reviews {
    /// Whether to load the pull requests now: if they are being loaded already, `loaded` says to
    /// do so again.
    pub fn start_loading(&mut self) -> bool {
        self.asked += 1;
        self.rechecks = 3;
        self.start_listing()
    }

    /// Whether to load the list alone now, as it isn't being loaded already.
    pub fn start_listing(&mut self) -> bool {
        if self.loading.is_some() {
            return false;
        }
        self.loading = Some(self.asked);
        true
    }

    /// Waits for those that go into the branches of the pull requests `merged` with
    /// `pull_request` to go into another, which the hosting service sees to after the merge.
    pub fn await_retargeting(&mut self, pull_request: &Reviewable, merged: &[u64]) {
        let is_next_in_stack = |it: &Reviewable| {
            (pull_request.stack.as_ref().zip(it.stack.as_ref()))
                .is_some_and(|(own, on)| on.number == own.number && on.position == own.position + 1)
        };
        let waiting = self.list.items.iter().filter(|it| {
            it.based_on.is_some_and(|number| merged.contains(&number)) || is_next_in_stack(it)
        });
        let waiting = waiting.map(|it| (it.summary.number, it.base_ref_name.clone()));
        self.retargeting.extend(waiting);
    }

    /// Whether to load the list again in a while, as the hosting service has yet to say which pull
    /// requests conflict, or to have one go into another branch than that of a merged one. That is
    /// done a few times at most, in case it never does, as where the merged branch is kept.
    pub fn wait_for_service(&mut self) -> bool {
        let items = &self.list.items;
        self.retargeting.retain(|(number, base)| {
            (items.iter()).any(|it| it.summary.number == *number && it.base_ref_name == *base)
        });
        if self.rechecks == 0 {
            self.retargeting.clear();
            return false;
        }
        let waits = !self.retargeting.is_empty() || items.iter().any(|it| it.conflicts.is_none());
        if waits {
            self.rechecks -= 1;
        }
        waits
    }

    /// Whether the list has nothing to show yet, rather than nothing to review.
    pub fn awaits_list(&self) -> bool {
        self.loading.is_some() && self.list.items.is_empty()
    }

    /// Takes the pull requests loaded, for a view `height` rows tall, or none if they couldn't
    /// be, and says whether to load them again.
    pub fn loaded(&mut self, loaded: Option<Loaded>, height: usize) -> bool {
        let asked_since = self.loading.take().is_some_and(|asked| asked != self.asked);
        for known in self.known.values_mut() {
            known.review.retry_commits();
        }
        if let Some(loaded) = loaded {
            self.list_again(loaded, height);
        }
        asked_since
    }

    /// Lists the pull requests `loaded`, keeping what is known of those listed already.
    pub fn list_again(&mut self, loaded: Loaded, height: usize) {
        let mut before = std::mem::take(&mut self.known);
        for pull_request in &loaded.pull_requests {
            let id = pull_request.id.clone();
            let (pull_request, remote) = (pull_request.clone(), loaded.remote.clone());
            let known = match before.remove(&id) {
                Some(mut known) => {
                    known.review.reopen(pull_request, remote);
                    known
                }
                None => Known::new(Review::new(pull_request, remote)),
            };
            self.known.insert(id, known);
        }
        self.list
            .set_keeping(loaded.pull_requests, height, |it| it.summary.number);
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

    fn selected_known(&self) -> Option<&Known> {
        self.known.get(&self.list.selected()?.id)
    }

    /// The review of the selected pull request.
    pub fn review(&self) -> Option<&Review> {
        Some(&self.selected_known()?.review)
    }

    /// Which changes of the selected pull request are shown, as `Review::since_label` has it.
    pub fn since_label(&self) -> String {
        self.review().map(Review::since_label).unwrap_or_default()
    }

    /// The review of pull request `id`, if it is still in the list.
    pub fn review_mut(&mut self, id: &str) -> Option<&mut Review> {
        Some(&mut self.known.get_mut(id)?.review)
    }

    /// Fetches the selected pull request's commits, if they haven't been, then finds the files
    /// that conflict in it.
    pub fn start_fetching(&mut self) -> Option<Command> {
        if self.is_fetching {
            return None;
        }
        let review = &mut self.known.get_mut(&self.list.selected()?.id)?.review;
        let fetch = if review.wants_commits() {
            let pull_request = &review.pull_request;
            Command::Review(ReviewCommand::FetchReviewCommits {
                commits: review.commits.clone(),
                base_tip: (pull_request.conflicts == Some(true))
                    .then(|| pull_request.base_tip.clone()),
            })
        } else {
            review.load_conflicts()?
        };
        self.is_fetching = true;
        Some(fetch)
    }

    /// Asks where the changes shown of the selected pull request start, if that is to be found.
    pub fn find_start(&mut self) -> Option<Command> {
        let id = &self.list.selected()?.id;
        self.known.get_mut(id)?.review.find_start()
    }

    /// Asks for the threads of the selected pull request, if they aren't up to date.
    pub fn load_threads(&mut self) -> Option<Command> {
        let known = self.selected_known()?;
        if known.threads_asked == Some(self.asked) || self.loading_threads.is_some() {
            return None;
        }
        let pull_request = known.review.pull_request.clone();
        self.loading_threads = Some(self.asked);
        Some(Command::Review(ReviewCommand::LoadReviewThreads(Box::new(
            pull_request,
        ))))
    }

    /// Takes the threads of pull request `id`. The last ones stay if they couldn't be loaded.
    pub fn threads_loaded(&mut self, id: &str, threads: Result<Threads, String>) {
        let asked = self.loading_threads.take().unwrap_or_default();
        let Some(known) = self.known.get_mut(id) else {
            return;
        };
        known.threads_asked = Some(asked);
        known.threads_error = None;
        match threads {
            Ok(threads) => known.review.threads = Some(threads),
            Err(error) if known.review.threads.is_none() => known.threads_error = Some(error),
            Err(_) => {}
        }
    }

    /// What the comments tab lists, unless it is still to be loaded or couldn't be.
    pub fn items(&self) -> Option<Vec<Item<'_>>> {
        Some(items(self.review()?.threads.as_ref()?))
    }

    /// Why the comments tab has nothing to list, if it couldn't be loaded.
    pub fn items_error(&self) -> Option<&str> {
        self.selected_known()?.threads_error.as_deref()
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

    /// The files of the selected pull request, if they are open.
    pub fn files(&self) -> Option<&Files> {
        self.files.as_ref().filter(|files| files.is_open)
    }

    pub fn files_mut(&mut self) -> Option<&mut Files> {
        self.files.as_mut().filter(|files| files.is_open)
    }

    /// The files open, with the review of their pull request.
    pub fn files_in_review(&mut self) -> Option<(&mut Files, &mut Review)> {
        let files = self.files.as_mut().filter(|files| files.is_open)?;
        let known = self.known.get_mut(&files.of)?;
        Some((files, &mut known.review))
    }

    /// Whether the files open are listed yet.
    pub fn is_listed(&self) -> bool {
        self.review().is_some_and(|review| review.listed.is_some())
    }

    /// Opens the files of the selected pull request, laid out as `options` has it. Those opened
    /// last keep what is collapsed.
    pub fn open_files(&mut self, options: Options) {
        let Some(id) = self.list.selected().map(|selected| selected.id.clone()) else {
            return;
        };
        let Some(known) = self.known.get_mut(&id) else {
            return;
        };
        known.review.want_viewed();
        match self.files.as_mut().filter(|files| files.of == id) {
            Some(files) => {
                files.is_open = true;
                files.tree.set_layout(options.layout);
            }
            None => {
                known.review.listed = None;
                self.files = Some(Files::new(id, options));
            }
        }
        self.going_to = None;
    }

    pub fn close_files(&mut self) {
        if let Some(files) = &mut self.files {
            files.is_open = false;
        }
    }

    /// Closes the files if they are of the pull request with `id`, and says whether it did.
    pub fn close_files_of(&mut self, id: &str) -> bool {
        let of_it = self.files().is_some_and(|files| files.of == id);
        if of_it {
            self.close_files();
        }
        of_it
    }

    /// Closes the files if their pull request is no longer the one selected, as once it is merged,
    /// and says whether it did.
    pub fn close_files_of_others(&mut self) -> bool {
        let selected = self.list.selected().map(|selected| &selected.id);
        let of_other = self
            .files()
            .is_some_and(|files| Some(&files.of) != selected);
        if of_other {
            self.close_files();
        }
        of_other
    }

    /// Asks for the files of the pull request whose files are open, if those listed are of other
    /// changes than it shows.
    pub fn list_files(&mut self) -> Option<Command> {
        let (files, review) = self.files_in_review()?;
        let range = review.range();
        if review.listed == range || files.listing == range {
            return None;
        }
        let load = review.load_files()?;
        files.listing = range;
        Some(load)
    }

    /// Has the files of every pull request listed again once it is open, and asks for those of the
    /// one that is.
    pub fn list_files_again(&mut self) -> Option<Command> {
        for known in self.known.values_mut() {
            known.review.listed = None;
        }
        self.list_files()
    }

    /// Takes the files listed in `range`, or closes them if they couldn't be, unless others are
    /// wanted by now, and says whether it did.
    pub fn files_listed(&mut self, range: DiffRange, listed: Option<Vec<File>>) -> bool {
        let files = self.files.as_mut();
        let Some(files) = files.filter(|files| files.listing.as_ref() == Some(&range)) else {
            return false;
        };
        files.listing = None;
        let Some(listed) = listed else {
            files.is_open = false;
            return true;
        };
        rebuild_tree(&mut files.tree, &mut files.list, |tree| {
            tree.set_files(listed);
        });
        if let Some(known) = self.known.get_mut(&files.of) {
            known.review.listed = Some(range);
        }
        true
    }

    /// Whether marks on the files open are yet to be made on the hosting service.
    pub fn is_marking(&self) -> bool {
        self.files().is_some() && self.review().is_some_and(Review::is_marking)
    }

    /// Asks which of the files open are viewed, if that may have changed.
    pub fn load_viewed(&mut self) -> Option<Command> {
        let (_, review) = self.files_in_review()?;
        review.load_viewed_if_wanted()
    }

    /// Notes that which of the files open are viewed may have changed.
    pub fn want_viewed(&mut self) {
        if let Some((_, review)) = self.files_in_review() {
            review.want_viewed();
        }
    }

    pub fn fetched(&mut self, commits: &Commits, fetched: &Result<FetchedCommits, String>) {
        self.is_fetching = false;
        for known in self.known.values_mut() {
            known.review.fetched(commits, fetched);
        }
    }

    /// Takes the files that conflict in merging `tips`, or none if they couldn't be found.
    pub fn conflicts_loaded(&mut self, tips: &Commits, files: Option<BTreeSet<BString>>) {
        self.is_fetching = false;
        for known in self.known.values_mut() {
            known.review.conflicts_loaded(tips, files.clone());
        }
    }
}

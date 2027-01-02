//! The open pull requests to review, and the commits their diffs are between
//! (`docs/contributing/internals/pull-requests.md`).

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::ops::Range;

pub use poorgit_core::reviews::{Commits, Loaded, Mark, Rechecks, rows_of};
use poorgit_core::{Command, DiffRange, FetchedCommits, GraphedCommits, Review, ReviewCommand};
use poorgit_filetree::{FileTree, Options};
use poorgit_git::File;
use poorgit_git::bstr::BString;
pub use poorgit_hosting::pull_request::{
    Item, can_stack, code_of, items, likely_below, place_name,
};
use poorgit_hosting::pull_request::{Reviewable, Thread, Threads, ViewedState};

use crate::commits::CommitList;
use crate::list::{ListState, Listed, rebuild_tree};
use crate::scrolling::{self, Scroll};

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
    /// The pull request's commits, which the commits panel lists meanwhile.
    pub commits: CommitList,
    listing: Option<DiffRange>,
}

impl Files {
    fn new(of: String, options: Options) -> Self {
        Self {
            of,
            is_open: true,
            tree: FileTree::new(options),
            list: ListState::default(),
            commits: CommitList::default(),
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
        self.list.select_only(row, self.tree.row_count(), height);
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

/// The pull requests being loaded.
#[derive(Debug)]
struct Loading {
    /// What `Reviews::asked` was as they were asked for.
    asked: u64,
    /// Whether it is only to bring the list up to date, which nobody asked for.
    only_for_list: bool,
}

#[derive(Debug, Default)]
pub struct Reviews {
    list: Listed<Reviewable>,
    tab: Tab,
    /// The first row shown of a tab other than the diff, which scrolls in its pane.
    offset: usize,
    /// Those of the pull request opened last.
    files: Option<Files>,
    /// The index of the item selected in the comments tab.
    item: usize,
    /// The thread whose lines to go to once the diff has been read as far.
    going_to: Option<Thread>,
    /// The ID of the pull request that `tab` is of.
    tab_of: String,
    loading: Option<Loading>,
    /// Whether there was no remote to list those of, which loading them again would only say, or
    /// ask about, again.
    lacks_remote: bool,
    /// By ID, those of the list.
    known: HashMap<String, Known>,
    /// Whether a pull request's commits are being fetched, or its conflicts found: only one at a
    /// time, so that moving through the list fetches just the ones stopped at.
    is_fetching: bool,
    /// Counts the times everything was asked for.
    asked: u64,
    rechecks: Rechecks,
    /// What `asked` was as the threads being loaded were asked for, one pull request's at a time.
    loading_threads: Option<u64>,
    /// Whether the key being held marks files as viewed, or as not, once it has marked any.
    held_mark: Option<bool>,
    /// The URLs of the videos being loaded to play.
    loading_videos: HashSet<String>,
}

impl Reviews {
    /// Whether to load the video at `url` now, as it isn't being loaded already.
    pub fn start_loading_video(&mut self, url: &str) -> bool {
        self.loading_videos.insert(url.to_owned())
    }

    pub fn video_loaded(&mut self, url: &str) {
        self.loading_videos.remove(url);
    }

    /// The pull requests that the branches panel lists.
    pub fn list(&self) -> &Listed<Reviewable> {
        &self.list
    }

    /// The list, to select, filter or search in.
    pub fn list_mut(&mut self) -> &mut Listed<Reviewable> {
        &mut self.list
    }

    /// Whether to load the pull requests now: if they are being loaded already, `loaded` says to
    /// do so again.
    pub fn start_loading(&mut self) -> bool {
        self.asked += 1;
        self.rechecks.renew();
        self.start_listing(false)
    }

    /// Whether to load the list alone now, as it isn't being loaded already, be it
    /// `only_for_list` to be brought up to date.
    pub fn start_listing(&mut self, only_for_list: bool) -> bool {
        if self.loading.is_some() {
            return false;
        }
        self.loading = Some(Loading {
            asked: self.asked,
            only_for_list,
        });
        true
    }

    /// Takes in an answer to loading the pull requests, which `lacks_remote` to list those of or
    /// not, and says whether it was only to bring the list up to date.
    pub fn answered(&mut self, lacks_remote: bool) -> bool {
        self.lacks_remote = lacks_remote;
        (self.loading.as_ref()).is_some_and(|loading| loading.only_for_list)
    }

    pub fn lacks_remote(&self) -> bool {
        self.lacks_remote
    }

    /// Waits for those that go into the branches of the pull requests `merged` with
    /// `pull_request` to go into another, which the hosting service sees to after the merge.
    pub fn await_retargeting(&mut self, pull_request: &Reviewable, merged: &[u64]) {
        (self.rechecks).await_retargeting(&self.list.items, pull_request, merged);
    }

    /// Whether to load the list again in a while, for what the hosting service is still working out.
    pub fn wait_for_service(&mut self) -> bool {
        self.rechecks.start(&self.list.items)
    }

    /// Whether the list has nothing to show yet, rather than nothing to review.
    pub fn awaits_list(&self) -> bool {
        self.loading.is_some() && self.list.items.is_empty()
    }

    /// Takes the pull requests loaded, for a view `height` rows tall, or none if they couldn't
    /// be, and says whether to load them again.
    pub fn loaded(&mut self, loaded: Option<Loaded>, height: usize) -> bool {
        let asked_since = (self.loading.take()).is_some_and(|loading| loading.asked != self.asked);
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

    pub fn tab(&self) -> Tab {
        self.tab
    }

    /// The first row shown of a tab other than the diff.
    pub fn offset(&self) -> usize {
        self.offset
    }

    /// Scrolls the tab, of `rows` rows in pages of `page`.
    pub fn scroll(&mut self, scroll: Scroll, page: usize, rows: usize) {
        self.offset = scroll.apply(self.offset, page, rows);
    }

    /// Brings `rows` of the tab into view.
    pub fn scroll_into_view(&mut self, page: usize, rows: Range<usize>) {
        self.offset = scrolling::scroll_into_view(self.offset, page, rows);
    }

    /// Takes note of the thread whose lines to go to, once the diff has been read as far.
    pub fn go_to(&mut self, thread: Thread) {
        self.going_to = Some(thread);
    }

    pub fn take_going_to(&mut self) -> Option<Thread> {
        self.going_to.take()
    }

    pub fn stop_going(&mut self) {
        self.going_to = None;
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
    fn review_mut(&mut self, id: &str) -> Option<&mut Review> {
        Some(&mut self.known.get_mut(id)?.review)
    }

    /// Shows the changes of pull request `id` made since commit `since`, or all of them, and lists
    /// their commits in a view `height` rows tall.
    pub fn show_since(&mut self, id: &str, since: Option<String>, height: usize) {
        if let Some(review) = self.review_mut(id) {
            review.show_since(since);
        }
        self.list_commits(height);
    }

    /// Takes in where the changes made to pull request `id` since commit `since` start. If that
    /// couldn't be found, all of them are shown, and their commits listed in a view `height` rows
    /// tall.
    pub fn start_found(
        &mut self,
        id: &str,
        commits: &Commits,
        since: &str,
        start: Result<String, String>,
        height: usize,
    ) -> Result<(), String> {
        let Some(review) = self.review_mut(id) else {
            return Ok(());
        };
        let found = review.start_found(commits, since, start);
        if found.is_err() {
            self.list_commits(height);
        }
        found
    }

    /// Takes in which files of pull request `id` are viewed, or none if they couldn't be loaded.
    pub fn viewed_loaded(
        &mut self,
        id: &str,
        viewed: Option<BTreeMap<String, ViewedState>>,
    ) -> Option<Command> {
        self.review_mut(id)?.viewed_loaded(viewed)
    }

    /// Takes in whether `marks` of files of pull request `id` were saved.
    pub fn marked(&mut self, id: &str, marks: usize, is_saved: bool) -> Option<Command> {
        self.review_mut(id)?.marked(marks, is_saved)
    }

    /// Fetches the selected pull request's commits, if they haven't been, then finds the files
    /// that conflict in it.
    pub fn start_fetching(&mut self) -> Option<Command> {
        if self.is_fetching {
            return None;
        }
        let review = &mut self.known.get_mut(&self.list.selected()?.id)?.review;
        let fetch = if review.wants_commits() {
            review.fetch_commits()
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

    /// Marks the files that `pick` picks as viewed, and selects the next with `select_next`, or
    /// marks them as not. While the key is held it goes on doing the one, or it would take the mark
    /// off the last file as soon as it is made.
    pub fn toggle_viewed<T>(
        &mut self,
        pick: impl FnOnce(&Files) -> Vec<&File>,
        select_next: impl FnOnce(&mut Files, &Review) -> T,
    ) -> Result<Option<(Command, Option<T>)>, String> {
        let held = self.held_mark;
        let Some((files, review)) = self.files_in_review() else {
            return Ok(None);
        };
        let picked = pick(files);
        let is_viewed = review.toggles_to_viewed(&picked);
        if held.is_some_and(|held| held != is_viewed) {
            return Ok(None);
        }
        let mark = review.mark(picked, is_viewed)?;
        let next = is_viewed.then(|| select_next(files, review));
        self.held_mark = Some(is_viewed);
        Ok(Some((mark, next)))
    }

    /// Lets the next key mark files as viewed or not, whatever the last did.
    pub fn key_released(&mut self) {
        self.held_mark = None;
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

    /// Whether the commits of the pull request whose files are open have yet to be fetched.
    pub fn awaits_commits(&self) -> bool {
        (self.files()).is_some_and(|files| files.commits.listed.items.is_empty())
            && self.review().is_some_and(Review::wants_commits)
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

    /// Lists the commits whose changes are shown of the pull request whose files are open, in a
    /// view `height` rows tall. The last ones stay while newer ones are fetched.
    pub fn list_commits(&mut self, height: usize) {
        let Some((files, review)) = self.files_in_review() else {
            return;
        };
        let history = review.history_shown();
        let list = &mut files.commits;
        if review.history().is_empty() || list.listed.items == history {
            return;
        }
        let GraphedCommits { commits, graph, .. } = history.to_vec().into();
        (list.listed).set_keeping(commits, height, |commit| commit.hash.clone());
        list.graph = graph;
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

    pub fn fetched(
        &mut self,
        commits: &Commits,
        fetched: &Result<FetchedCommits, String>,
        height: usize,
    ) {
        self.is_fetching = false;
        for known in self.known.values_mut() {
            known.review.fetched(commits, fetched);
        }
        self.list_commits(height);
    }

    /// Takes the files that conflict in merging `tips`, or none if they couldn't be found.
    pub fn conflicts_loaded(&mut self, tips: &Commits, files: Option<BTreeSet<BString>>) {
        self.is_fetching = false;
        for known in self.known.values_mut() {
            known.review.conflicts_loaded(tips, files.clone());
        }
    }
}

//! The open pull requests to review, and the commits their diffs are between
//! (`docs/contributing/internals/pull-requests.md`).

use std::collections::{BTreeMap, HashMap};

pub use poorgit_core::reviews::{
    Commits, Item, Loaded, Mark, code_of, items, place_name, place_of, rows_of,
};
use poorgit_filetree::{FileTree, Node, Options};
use poorgit_git::File;
use poorgit_git::bstr::{BStr, BString, ByteSlice};
use poorgit_hosting::pull_request::{Reviewable, Thread, Threads, ViewedState};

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

/// The files of a pull request, shown in place of the list, and which of them the user has viewed.
#[derive(Debug)]
pub struct Files {
    /// The ID of the pull request they are of.
    of: String,
    /// They are kept once closed, for marks being sent then to show when they are opened again.
    is_open: bool,
    pub tree: FileTree,
    pub list: ListState,
    /// The commits whose files `tree` has, once they are listed.
    listed: Option<Commits>,
    listing: Option<Commits>,
    /// By path, once it is loaded.
    viewed: Option<BTreeMap<String, ViewedState>>,
    /// Whether `viewed` is to be loaded, as it is out of date, or may be.
    wants_viewed: bool,
    is_loading_viewed: bool,
    /// How many marks are being sent. What is loaded meanwhile may lack them.
    marking: usize,
}

const LOADING: &str = "Which files you have viewed is still being loaded";
const UNLISTED: &str = "The pull request doesn't list this file, so it can't be marked";

/// The files to mark as viewed, or as not `viewed`, in the diff to `head`.
#[derive(Debug, PartialEq, Eq)]
pub struct Marked {
    pub head: String,
    pub paths: Vec<String>,
    pub viewed: bool,
}

impl Files {
    fn new(of: String, options: Options) -> Self {
        Self {
            of,
            is_open: true,
            tree: FileTree::new(options),
            list: ListState::default(),
            listed: None,
            listing: None,
            viewed: None,
            wants_viewed: true,
            is_loading_viewed: false,
            marking: 0,
        }
    }

    pub fn is_listed(&self) -> bool {
        self.listed.is_some()
    }

    fn state_at(&self, path: &BString) -> Option<ViewedState> {
        self.viewed.as_ref()?.get(path.to_str().ok()?).copied()
    }

    /// Whether the user has viewed `node`: all of the files in a directory, or if any changed
    /// since, that. None while it isn't known.
    pub fn viewed(&self, node: &Node) -> Option<ViewedState> {
        node.files()
            .filter_map(|file| self.state_at(&file.path))
            .max()
    }

    /// How many files the user has viewed, and of how many, once that is known.
    pub fn viewed_count(&self) -> Option<(usize, usize)> {
        self.viewed.as_ref()?;
        let files = self.tree.files().iter();
        let states: Vec<_> = files.filter_map(|file| self.state_at(&file.path)).collect();
        let viewed = states.iter().filter(|&&state| state == ViewedState::Viewed);
        Some((viewed.count(), states.len()))
    }

    /// Marks the selected files as viewed, or if they all are, as not, and gives those to mark on
    /// the hosting service too, or why there are none.
    pub fn toggle_selected(&mut self) -> Result<Marked, &'static str> {
        let nodes = self.tree.nodes(self.list.selected_range());
        let paths = nodes.into_iter().flat_map(Node::files);
        self.toggle_viewed(paths.map(|file| file.path.to_string()).collect())
    }

    /// Marks the files at `paths` as `toggle_selected` does.
    fn toggle_viewed(&mut self, paths: Vec<String>) -> Result<Marked, &'static str> {
        let states = self.viewed.as_ref().ok_or(LOADING)?;
        let (already, yet): (Vec<_>, Vec<_>) = paths
            .into_iter()
            .filter(|path| states.contains_key(path))
            .partition(|path| states[path] == ViewedState::Viewed);
        if yet.is_empty() {
            self.mark(already, false)
        } else {
            self.mark(yet, true)
        }
    }

    /// Marks the file at `path` as viewed, and gives it to mark on the hosting service too, unless
    /// it is already, or says why it can't be.
    pub fn mark_viewed(&mut self, path: &str) -> Result<Option<Marked>, &'static str> {
        match self.viewed.as_ref().ok_or(LOADING)?.get(path) {
            None => Err(UNLISTED),
            Some(ViewedState::Viewed) => Ok(None),
            Some(_) => self.mark(vec![path.to_owned()], true).map(Some),
        }
    }

    fn mark(&mut self, paths: Vec<String>, viewed: bool) -> Result<Marked, &'static str> {
        if paths.is_empty() {
            return Err(UNLISTED);
        }
        let head = self.listed.as_ref().ok_or(LOADING)?.head.clone();
        let states = self.viewed.as_mut().ok_or(LOADING)?;
        let state = if viewed {
            ViewedState::Viewed
        } else {
            ViewedState::Unviewed
        };
        states.extend(paths.iter().map(|path| (path.clone(), state)));
        self.marking += 1;
        // What is being loaded may be from before the mark.
        self.wants_viewed |= self.is_loading_viewed;
        Ok(Marked {
            head,
            paths,
            viewed,
        })
    }

    /// Selects the next file that the user has yet to view as it is now, from what is selected.
    /// Says so if there is none.
    pub fn select_next_unviewed(&mut self, height: usize) -> Result<(), &'static str> {
        let rows = self.tree.rows();
        let selected = rows.get(self.list.selected).map(|row| row.node);
        let start = selected
            .and_then(|node| {
                let index = self.position(node.files().next()?.path.as_ref())?;
                Some(if node.is_file() { index + 1 } else { index })
            })
            .unwrap_or_default();
        self.select_unviewed_from(start, height)
    }

    /// Selects the next file after `path` that the user has yet to view as it is now. Says so if
    /// there is none.
    pub fn select_unviewed_after(&mut self, path: &str, height: usize) -> Result<(), &'static str> {
        let start = self.position(path.into()).map_or(0, |index| index + 1);
        self.select_unviewed_from(start, height)
    }

    fn position(&self, path: &BStr) -> Option<usize> {
        self.tree.root().files().position(|file| file.path == path)
    }

    /// Goes through the files from the one at `start`, starting again from the top after the last,
    /// in a view `height` rows tall.
    fn select_unviewed_from(&mut self, start: usize, height: usize) -> Result<(), &'static str> {
        const NONE: &str = "You have viewed every file";
        let files: Vec<_> = self.tree.root().files().map(|file| &file.path).collect();
        let next = (files.iter().cycle().skip(start).take(files.len()))
            .find(|path| {
                self.state_at(path)
                    .is_some_and(|state| state != ViewedState::Viewed)
            })
            .ok_or(NONE)?;
        let next = (*next).clone();
        let row = self.tree.reveal(next.as_ref()).ok_or(NONE)?;
        self.list.range = None;
        self.list.select(row, self.tree.rows().len(), height);
        Ok(())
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

    /// The commits that the selected pull request's diff is from and to, once they are fetched.
    pub fn selected_range(&self) -> Option<(String, String)> {
        let from = self.selected_merge_base()?.as_ref().ok()?;
        Some((from.clone(), self.selected_commits()?.head))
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

    /// The files of the selected pull request, if they are open.
    pub fn files(&self) -> Option<&Files> {
        self.files.as_ref().filter(|files| files.is_open)
    }

    pub fn files_mut(&mut self) -> Option<&mut Files> {
        self.files.as_mut().filter(|files| files.is_open)
    }

    /// Opens the files of the selected pull request, laid out as `options` has it. Those opened
    /// last keep what is collapsed.
    pub fn open_files(&mut self, options: Options) {
        let Some(selected) = self.list.selected() else {
            return;
        };
        match self.files.as_mut().filter(|files| files.of == selected.id) {
            Some(files) => {
                files.is_open = true;
                files.wants_viewed = true;
                files.tree.set_layout(options.layout);
            }
            None => self.files = Some(Files::new(selected.id.clone(), options)),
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

    /// The commits to list the files between now, and where the diff between them starts, if the
    /// open files are of others.
    pub fn start_listing_files(&mut self) -> Option<(Commits, String)> {
        let commits = self.selected_commits()?;
        let merge_base = self.selected_merge_base()?.as_ref().ok()?.clone();
        let files = self.files_mut()?;
        if files.listed.as_ref() == Some(&commits) || files.listing.as_ref() == Some(&commits) {
            return None;
        }
        files.listing = Some(commits.clone());
        Some((commits, merge_base))
    }

    /// Takes the files listed between `commits`, or closes them if they couldn't be, unless others
    /// are wanted by now. New commits take marks off the files they change.
    pub fn files_listed(&mut self, commits: Commits, listed: Option<Vec<File>>) {
        let files = self.files.as_mut();
        let Some(files) = files.filter(|files| files.listing.as_ref() == Some(&commits)) else {
            return;
        };
        files.listing = None;
        match listed {
            Some(listed) => {
                rebuild_tree(&mut files.tree, &mut files.list, |tree| {
                    tree.set_files(listed);
                });
                files.wants_viewed |= files.is_listed();
                files.listed = Some(commits);
            }
            None => files.is_open = false,
        }
    }

    pub fn want_viewed(&mut self) {
        if let Some(files) = &mut self.files {
            files.wants_viewed = true;
        }
    }

    /// The pull request to load the viewed files of now, if they are wanted and no mark is on its
    /// way, which they might lack.
    pub fn start_loading_viewed(&mut self) -> Option<Reviewable> {
        let files = self.files_mut()?;
        if !files.wants_viewed || files.is_loading_viewed || files.marking > 0 {
            return None;
        }
        files.wants_viewed = false;
        files.is_loading_viewed = true;
        self.list.selected().cloned()
    }

    /// Takes which files of pull request `id` the user has viewed, unless a mark was made since
    /// they were asked for. The last ones stay if they couldn't be loaded.
    pub fn viewed_loaded(&mut self, id: &str, viewed: Option<BTreeMap<String, ViewedState>>) {
        if let Some(files) = self.files.as_mut().filter(|files| files.of == id) {
            files.is_loading_viewed = false;
            if !files.wants_viewed && viewed.is_some() {
                files.viewed = viewed;
            }
        }
    }

    /// Takes that marks were made on pull request `id`, or if they weren't, asks for what is so.
    pub fn marked(&mut self, id: &str, succeeded: bool) {
        if let Some(files) = self.files.as_mut().filter(|files| files.of == id) {
            files.marking = files.marking.saturating_sub(1);
            files.wants_viewed |= !succeeded;
        }
    }

    pub fn fetched(&mut self, commits: Commits, merge_base: Result<String, String>) {
        self.fetching = None;
        self.merge_bases.insert(commits, merge_base);
    }
}

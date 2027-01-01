//! Reviewing and merging pull requests.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;

use poorgit_core::{
    AgentCommand, Changes, Command, DiffRange, DiffSelection, FetchedCommits, Review,
    ReviewCommand, ReviewEvent, Source, merging,
};
use poorgit_diff::FileLines;
use poorgit_diff::selection::{self, Selection};
use poorgit_filetree::Node;
use poorgit_git::bstr::BString;
use poorgit_git::{File, short_hash};
use poorgit_hosting::forge::{Fetched, HostedRemote};
use poorgit_hosting::pull_request::{
    AutoMerge, Comment, Merge, MergeMethod, MergeOffer, ReviewChange, ReviewRequest, Reviewable,
    StackLink, Thread, Threads, Verdict, ViewedState,
};

use super::keys::ViewKey;
use super::{
    Action, App, CommitsTab, CopyAction, DELETING, Effect, FINDING_BASE_REMOTES, FileAction,
    LOADING_MERGES, LOADING_REVIEWS, LOADING_STACK_LINK, Move, NO_COMMENTS, Navigation,
    PullRequestAction, SAVING_VIEWED, SENDING, STILL_READING, View,
};
use crate::keybindings::Key;
use crate::layout::Panel;
use crate::pane::PaneId;
use crate::popup::{Chosen, Confirmed, Popup, TextBox, ThreadReader, Written};
use crate::scrolling::{self, Scroll};
use crate::text_input::TextInput;
use crate::{reviews, status, view};

/// What a key does in the review of a pull request, or with comments on a diff.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReviewAction {
    ReadComments,
    /// Opens the selected pull request's files, to review their diffs.
    Open,
    ToggleViewed,
    ToggleFileViewed,
    NextUnviewed,
    /// Chooses which changes of the pull request to show, such as those since a commit.
    ChangesSince,
    /// Goes from the comment selected in the comments tab to its lines in the diff.
    GoToComment,
    Comment,
    DeleteComment,
    Submit,
}

impl ReviewAction {
    pub(super) fn description(self) -> &'static str {
        match self {
            ReviewAction::ReadComments => "Read comments",
            ReviewAction::Open => "Review",
            ReviewAction::ToggleViewed => "Toggle viewed",
            ReviewAction::ToggleFileViewed => "Toggle file viewed",
            ReviewAction::NextUnviewed => "Go to next unviewed file",
            ReviewAction::ChangesSince => "Show changes since",
            ReviewAction::GoToComment => "Go to the comment's lines",
            ReviewAction::Comment => "Comment",
            ReviewAction::DeleteComment => "Delete pending comment",
            ReviewAction::Submit => "Submit review",
        }
    }
}

impl App {
    pub(super) fn review_event(&mut self, event: ReviewEvent) -> Vec<Effect> {
        match event {
            ReviewEvent::BaseRemotesFound(found) => {
                self.base_remotes_found(found);
            }
            ReviewEvent::ReviewsCached(cached) => {
                return self.reviews_cached(cached);
            }
            ReviewEvent::ReviewsLoaded(result) => {
                return self.reviews_loaded(result);
            }
            ReviewEvent::ReviewThreadsLoaded { id, threads } => {
                return self.review_threads_loaded(&id, threads);
            }
            ReviewEvent::CommentDeleted { result, .. } => {
                return self.comment_deleted(result);
            }
            ReviewEvent::Reviewed { request, result } => {
                return self.reviewed(&request, result);
            }
            ReviewEvent::ReviewCommitsFetched { commits, fetched } => {
                return self.review_commits_fetched(&commits, &fetched);
            }
            ReviewEvent::ReviewConflictsLoaded { tips, files } => {
                return self.review_conflicts_loaded(&tips, files);
            }
            ReviewEvent::MergesLoaded {
                pull_request,
                merges,
            } => return self.merges_loaded(*pull_request, merges),
            ReviewEvent::StackLinkLoaded { pull_request, link } => {
                self.stack_link_loaded(*pull_request, link);
            }
            ReviewEvent::ReviewFilesLoaded { range, files } => {
                return self.review_files_loaded(range, files);
            }
            ReviewEvent::ReviewStartFound {
                id,
                commits,
                since,
                start,
            } => return self.review_start_found(&id, &commits, &since, start),
            ReviewEvent::ViewedFilesLoaded { id, viewed } => {
                return self.viewed_files_loaded(&id, viewed);
            }
            ReviewEvent::ImageLoaded { url, image } => self.pictures.loaded(url, image),
            ReviewEvent::MarkedViewed { id, marks, result } => {
                return self.marked_viewed(&id, marks, result);
            }
        }
        vec![]
    }

    pub(super) fn act_on_review(&mut self, action: ReviewAction) -> Vec<Effect> {
        match action {
            ReviewAction::ReadComments => return self.read_threads(),
            ReviewAction::Comment => return self.comment(),
            ReviewAction::GoToComment => return self.go_to_selected_item(),
            ReviewAction::DeleteComment => self.delete_selected_comment(),
            ReviewAction::Submit => self.open_submit_review_menu(),
            ReviewAction::Open => return self.open_review_files(),
            ReviewAction::ToggleViewed => return self.toggle_viewed(),
            ReviewAction::ToggleFileViewed => return self.toggle_file_viewed(),
            ReviewAction::NextUnviewed => return self.select_next_unviewed(),
            ReviewAction::ChangesSince => return self.offer_changes_since(),
        }
        vec![]
    }

    /// Whether what has focus is over a pull request to review.
    pub(super) fn is_reviewing(&self) -> bool {
        self.view(self.focused).is_of_reviews()
    }

    /// Whether the commits panel lists the commits of a pull request, as its files are open.
    pub(super) fn lists_review_commits(&self) -> bool {
        self.commits_tab == CommitsTab::Commits && self.view(Panel::Branches) == View::ReviewFiles
    }

    fn list_review_commits(&mut self) {
        self.reviews.list_commits(self.panel_height(Panel::Commits));
    }

    pub(super) fn review_commits_fetched(
        &mut self,
        commits: &reviews::Commits,
        fetched: &Result<FetchedCommits, String>,
    ) -> Vec<Effect> {
        self.reviews.fetched(commits, fetched);
        self.list_review_commits();
        if self.is_reviewing() {
            return self.show_selected_diff();
        }
        if self.focused == Panel::Commits && self.lists_review_commits() {
            let mut effects = self.show_selected_diff();
            effects.extend(self.load_review_files());
            return effects;
        }
        vec![]
    }

    /// The tab of the pull request selected to review that the main pane shows, if it is over one.
    pub fn review_tab(&self) -> Option<reviews::Tab> {
        (self.view(self.focused) == View::PullRequests && self.reviews.list.selected().is_some())
            .then_some(self.reviews.tab)
    }

    /// The tab shown in place of a diff, if one is.
    pub fn review_page(&self) -> Option<reviews::Tab> {
        self.review_tab().filter(|&tab| tab != reviews::Tab::Diff)
    }

    pub(super) fn reload_reviews_shown(&mut self) -> Vec<Effect> {
        if !self.view(Panel::Branches).is_of_reviews() {
            return vec![];
        }
        self.reviews.want_viewed();
        self.load_reviews()
    }

    /// Loads the open pull requests again, and the comments on the selected one, and what its files
    /// lack, if they are open.
    pub(super) fn load_reviews(&mut self) -> Vec<Effect> {
        if !self.capabilities.reviews {
            return vec![];
        }
        self.pictures.retry();
        let mut effects = Vec::new();
        if self.reviews.start_loading() {
            self.statuses.start(LOADING_REVIEWS);
            effects.push(Effect::Core(Command::Review(ReviewCommand::LoadReviews)));
        }
        effects.extend(self.load_review_threads());
        effects.extend(self.load_review_files());
        effects
    }

    /// Loads the open pull requests again without saying so, as the user didn't ask for it.
    pub(super) fn recheck_reviews(&mut self) -> Vec<Effect> {
        if self.reviews.start_listing() {
            vec![Effect::Core(Command::Review(ReviewCommand::LoadReviews))]
        } else {
            vec![]
        }
    }

    /// Loads the open pull requests again if their list is shown, for the list alone: what is
    /// loaded is dropped if one is being read by then.
    pub(super) fn recheck_reviews_listed(&mut self) -> Vec<Effect> {
        let is_listed = self.view(Panel::Branches) == View::PullRequests;
        if !is_listed || self.is_reading_review() || self.reviews.lacks_remote {
            return vec![];
        }
        let effects = self.recheck_reviews();
        self.reviews.loading_for_list |= !effects.is_empty();
        effects
    }

    /// Whether a pull request is being read, which would go from the screen if a list loaded
    /// meanwhile no longer had it.
    fn is_reading_review(&self) -> bool {
        self.reviews.files().is_some() || (self.main_focused() && self.is_reviewing())
    }

    /// Loads what the open files of a pull request lack: the files, or which are viewed.
    fn load_review_files(&mut self) -> Vec<Effect> {
        let files = self.reviews.list_files();
        let viewed = self.reviews.load_viewed();
        files.into_iter().chain(viewed).map(Effect::Core).collect()
    }

    pub(super) fn review_files_loaded(
        &mut self,
        range: DiffRange,
        files: Result<Vec<File>, String>,
    ) -> Vec<Effect> {
        if let Err(error) = &files {
            self.notice = Some(error.clone());
        }
        let has_none = files.as_ref().is_ok_and(Vec::is_empty);
        let had_review_commits = self.lists_review_commits();
        let is_wanted = self.reviews.files_listed(range, files.ok());
        self.clamp_list(Panel::Branches);
        if !self.is_reviewing() {
            return self.show_commits_after_review(had_review_commits);
        }
        let mut effects = self.show_in_order(View::ReviewFiles);
        let since = self.reviews.since_label();
        if has_none && is_wanted && !since.is_empty() {
            effects.push(self.toast(format!("No changes{since}"), status::Kind::Toast));
        }
        effects
    }

    /// Asks which changes to show of the selected pull request.
    pub(super) fn offer_changes_since(&mut self) -> Vec<Effect> {
        let Some(review) = self.reviews.review() else {
            return vec![];
        };
        if review.wants_commits() {
            return self.refuse("The pull request's commits are still being fetched");
        }
        let pull_request = &review.pull_request;
        let title = format!("Show which changes of #{}?", pull_request.summary.number);
        let items: Vec<_> = (review.changes_to_show().iter())
            .map(|changes| {
                let (label, key) = match changes {
                    Changes::All => ("All changes".to_owned(), Some('a')),
                    Changes::SinceReview(head) => {
                        let label = format!("Since your last review, of {}", short_hash(head));
                        (label, Some('r'))
                    }
                    Changes::LastCommits { count, first, .. } => {
                        let label = match count {
                            1 => format!("Last commit: {}", first.subject),
                            _ => format!("Last {count} commits, from: {}", first.subject),
                        };
                        (label, char::from_digit(*count, 10))
                    }
                };
                let chosen = Chosen::ShowChanges {
                    id: pull_request.id.clone(),
                    since: changes.since(),
                };
                (label, key, chosen)
            })
            .collect();
        self.open_menu(title, items);
        vec![]
    }

    pub(super) fn show_changes(&mut self, id: &str, since: Option<String>) -> Vec<Effect> {
        if let Some(review) = self.reviews.review_mut(id) {
            review.show_since(since);
        }
        self.list_review_commits();
        self.show_selected_diff()
    }

    pub(super) fn review_start_found(
        &mut self,
        id: &str,
        commits: &reviews::Commits,
        since: &str,
        start: Result<String, String>,
    ) -> Vec<Effect> {
        let review = self.reviews.review_mut(id);
        let found = review.map(|review| review.start_found(commits, since, start));
        if let Some(Err(error)) = found {
            self.alert(error);
            self.list_review_commits();
        }
        if self.is_reviewing() {
            self.show_selected_diff()
        } else {
            vec![]
        }
    }

    /// Marks the selected files of the pull request as viewed, and shows the next one to view, or
    /// marks them as not. That shows at once, and is taken back if it can't be sent.
    pub(super) fn toggle_viewed(&mut self) -> Vec<Effect> {
        let height = self.panel_height(self.focused);
        self.toggle_viewed_of(
            |files| {
                let nodes = files.tree.nodes(files.list.selected_range());
                nodes.into_iter().flat_map(Node::files).collect()
            },
            |files, review| files.select_next_unviewed(review, height),
        )
    }

    /// Does as `toggle_viewed`, for the file of the diff that the selection is in.
    pub(super) fn toggle_file_viewed(&mut self) -> Vec<Effect> {
        let height = self.panel_height(self.focused);
        let Some(shown) = &self.main.shown else {
            return vec![];
        };
        // Until the next file's diff shows, pressing the key again would take the mark off the
        // file just viewed.
        if (self.main.pending_request()).is_some_and(|next| !next.same_content(&shown.diff.request))
        {
            return vec![];
        }
        let path = self
            .main
            .selection
            .and_then(|selection| {
                let lines = shown.diff_lines();
                let (path, _) = poorgit_diff::line_to_edit(&lines, selection.cursor)?;
                Some(path.to_owned())
            })
            .unwrap_or_else(|| shown.diff.request.path.to_string());
        self.toggle_viewed_of(
            |files| {
                let files = files.tree.files().iter();
                files.filter(|file| file.path == path).collect()
            },
            |files, review| files.select_unviewed_after(review, &path, height),
        )
    }

    /// Marks the files that `pick` gives as viewed, and shows the one that `select_next` selects,
    /// or marks them as not. While the key is held it goes on doing the one, or it would take the
    /// mark off the last file as soon as it is made.
    fn toggle_viewed_of(
        &mut self,
        pick: impl FnOnce(&reviews::Files) -> Vec<&File>,
        select_next: impl FnOnce(&mut reviews::Files, &Review) -> Result<(), &'static str>,
    ) -> Vec<Effect> {
        let Some((files, review)) = self.reviews.files_in_review() else {
            return vec![];
        };
        let picked = pick(files);
        let is_viewed = review.toggles_to_viewed(&picked);
        if self.held_mark.is_some_and(|held| held != is_viewed) {
            return vec![];
        }
        let mark = match review.mark(picked, is_viewed) {
            Ok(mark) => mark,
            Err(refused) => return self.refuse(refused),
        };
        self.held_mark = Some(is_viewed);
        let next = is_viewed.then(|| select_next(files, review));
        self.statuses.start(SAVING_VIEWED);
        let mut effects = vec![Effect::Core(mark)];
        if let Some(next) = next {
            effects.extend(self.show_unviewed(next));
        }
        effects
    }

    /// Shows the diff of the file to view next, or says that there is none.
    fn show_unviewed(&mut self, next: Result<(), &'static str>) -> Vec<Effect> {
        match next {
            Ok(()) => self.show_selected_diff(),
            Err(none) => vec![self.toast(none.to_owned(), status::Kind::SuccessToast)],
        }
    }

    pub(super) fn select_next_unviewed(&mut self) -> Vec<Effect> {
        let height = self.panel_height(self.focused);
        let Some((files, review)) = self.reviews.files_in_review() else {
            return vec![];
        };
        let next = files.select_next_unviewed(review, height);
        self.show_unviewed(next)
    }

    fn load_review_threads(&mut self) -> Vec<Effect> {
        let load = self.reviews.load_threads();
        load.into_iter().map(Effect::Core).collect()
    }

    /// Shows the pull requests that an earlier run cached, while they are loaded.
    pub(super) fn reviews_cached(&mut self, cached: reviews::Loaded) -> Vec<Effect> {
        let height = self.panel_height(Panel::Branches);
        self.reviews.list_again(cached, height);
        if self.is_reviewing() {
            return self.show_selected_diff();
        }
        vec![]
    }

    pub(super) fn reviews_loaded(
        &mut self,
        result: Result<Fetched<reviews::Loaded>, String>,
    ) -> Vec<Effect> {
        self.statuses.stop(LOADING_REVIEWS);
        let for_list = std::mem::take(&mut self.reviews.loading_for_list);
        self.reviews.lacks_remote = matches!(result, Ok(Fetched::NoRemotes | Fetched::AskBase(_)));
        let loaded = match result {
            Ok(Fetched::Found(_)) if for_list && self.is_reading_review() => None,
            Ok(Fetched::Found(loaded)) => Some(loaded),
            Ok(Fetched::NoRemotes) => {
                self.notice = Some(self.forges.no_remotes());
                None
            }
            Ok(Fetched::AskBase(remotes)) => {
                self.ask_for_base_remote(remotes);
                None
            }
            Err(error) => {
                self.notice = Some(error);
                None
            }
        };
        let height = self.panel_height(Panel::Branches);
        let mut effects = Vec::new();
        if self.reviews.loaded(loaded, height) {
            effects.extend(self.load_reviews());
        } else if self.reviews.wait_for_service() {
            effects.push(Effect::WaitForService);
        }
        let had_review_commits = self.lists_review_commits();
        if self.reviews.close_files_of_others() {
            self.notice = Some("The pull request is no longer among the open ones".into());
        }
        if self.is_reviewing() {
            effects.extend(self.show_selected_diff());
        } else if self.focused == Panel::Commits && self.lists_review_commits() {
            effects.extend(self.fetch_for_review());
        } else {
            effects.extend(self.show_commits_after_review(had_review_commits));
        }
        effects
    }

    /// With focus in the commits panel, shows what it has selected if it listed the commits of a
    /// pull request that has been closed since.
    fn show_commits_after_review(&mut self, had_review_commits: bool) -> Vec<Effect> {
        if had_review_commits && !self.lists_review_commits() && self.focused == Panel::Commits {
            return self.show_selected_diff();
        }
        vec![]
    }

    /// Asks for a comment on what is selected: for the review of the pull request shown, as a
    /// reply if it is one of its comments, or else for a coding agent.
    pub(super) fn comment(&mut self) -> Vec<Effect> {
        if self.review_page().is_some() {
            self.reply_to_selected_item();
            vec![]
        } else if self.is_reviewing() {
            self.comment_in_review()
        } else {
            self.comment_to_agent()
        }
    }

    /// Asks for a comment on the selected lines, change unit or entity of the pull request's diff.
    fn comment_in_review(&mut self) -> Vec<Effect> {
        let (Some(selection), Some(shown)) = (self.main.selection, &self.main.shown) else {
            return vec![];
        };
        let Some(review) = self.under_review(&shown.diff.request.source) else {
            return vec![];
        };
        if self.main.selects_unread() {
            return self.refuse(STILL_READING);
        }
        let selected: Vec<_> = shown.selected_lines(selection).collect();
        let source = &shown.diff.request.source;
        let place = match review.place_of(source, &selected, selection.selects_blocks()) {
            Ok(place) => place,
            Err(refused) => return self.refuse(refused),
        };
        let Some(on) = review.comment_on(source, FileLines::of(selected)) else {
            return vec![];
        };
        let pull_request = &review.pull_request;
        let number = pull_request.summary.number;
        let name = [
            self.selected_breadcrumb(PaneId::Main),
            Some(reviews::place_name(&place)),
        ];
        let name: Vec<_> = name.into_iter().flatten().collect();
        self.write(
            format!("Comment on #{number} · {}", name.join(" · ")),
            Written::ReviewComment {
                pull_request: pull_request.clone(),
                place,
                on,
            },
        );
        vec![]
    }

    /// Opens a box to type text in, with what was typed in it before if it was closed without
    /// sending it. A comment to an agent goes on wherever it is on now, as the agent's changes
    /// since can have moved its lines.
    pub(super) fn write(&mut self, title: String, then: Written) {
        self.write_from(title, "", then);
    }

    /// As `write`, but a box with nothing typed in it before starts with `suggested`.
    pub(super) fn write_from(&mut self, title: String, suggested: &str, then: Written) {
        let unsent = self.unsent.take_if(|unsent| {
            // Several threads may be on the same lines.
            (unsent.title == title && unsent.then.thread() == then.thread())
                || (unsent.then.is_for_agent() && then.is_for_agent())
        });
        let is_for_review = matches!(then, Written::ReviewComment { .. } | Written::Reply(_));
        self.popups.show(Popup::TextBox(TextBox {
            title,
            input: unsent.map_or_else(|| TextInput::new(suggested, true), |unsent| unsent.input),
            then,
            failed: None,
            offers_agent: is_for_review && self.capabilities.agents,
            for_agent: None,
        }));
    }

    /// The lines that a comment for an agent typed in `text_box` is on, and its text: with the
    /// thread, if it is a reply to one.
    fn written_for_agent(&self, text_box: &TextBox) -> Result<(DiffSelection, String), String> {
        let text = text_box.input.text().trim();
        match &text_box.then {
            Written::Reply(reader) => {
                const NOT_SHOWN: &str = "The pull request's diff isn't shown yet";
                let thread = reader.thread().ok_or("There is no comment to reply to")?;
                let diff = &self.main.shown.as_ref().ok_or(NOT_SHOWN)?.diff;
                let source = &diff.request.source;
                let review = self.under_review(source).ok_or(NOT_SHOWN)?;
                let (lines, text) = review.thread_for_agent(&thread.id, diff, text)?;
                Ok((review.comment_on(source, lines).ok_or(NOT_SHOWN)?, text))
            }
            Written::AgentComment(on) | Written::ReviewComment { on, .. } => {
                match text_box.then.refuses_empty().filter(|_| text.is_empty()) {
                    Some(refused) => Err(refused.into()),
                    None => Ok((on.clone(), text.to_owned())),
                }
            }
            Written::Review { .. } | Written::Merge { .. } => {
                Err("Only a comment can go to an agent".into())
            }
        }
    }

    /// Writes the comment for an agent that is typed in `text_box`, which is kept until an agent
    /// has it, or opened again if it can't go to one.
    pub(super) fn give_to_agent(&mut self, text_box: TextBox) -> Vec<Effect> {
        let (on, text) = match self.written_for_agent(&text_box) {
            Ok(written) => written,
            Err(error) => {
                self.popups.show(Popup::TextBox(text_box));
                return self.refuse(error);
            }
        };
        if let Written::Reply(reader) = &text_box.then {
            self.main.go_back(reader.before);
        }
        self.unsent = Some(TextBox {
            for_agent: Some(text.clone()),
            ..text_box
        });
        vec![Effect::Core(Command::Agent(AgentCommand::WriteComment {
            on,
            text,
        }))]
    }

    /// The review of the pull request whose diff `source` is, if it is the one selected to review.
    /// New commits leave the last diff shown until theirs is drawn.
    pub(super) fn under_review(&self, source: &Source) -> Option<&Review> {
        let review = self.reviews.review()?;
        (self.is_reviewing() && review.is_diff(source)).then_some(review)
    }

    /// The mark of the comments on each of `rows` of `pane`'s rendering, or `None` unless it is
    /// the diff of a pull request.
    pub fn thread_marks(
        &self,
        pane: PaneId,
        rows: std::ops::Range<usize>,
    ) -> Option<Vec<Option<reviews::Mark>>> {
        let shown = self.pane(pane).shown.as_ref()?;
        let source = &shown.diff.request.source;
        let threads = self.under_review(source)?.threads_on(source);
        let lines = shown.diff_lines();
        let mark = |lines: &Vec<_>| {
            let marks = threads.iter();
            marks
                .filter_map(|thread| reviews::Mark::of(thread, lines))
                .max()
        };
        Some(rows.map(|row| lines.get(row).and_then(mark)).collect())
    }

    /// The threads on the pull request whose diff the main pane shows, if it shows one.
    pub(super) fn threads_under_review(&self) -> Vec<&Thread> {
        let source = (self.main.shown.as_ref()).map(|shown| &shown.diff.request.source);
        source
            .and_then(|source| Some(self.under_review(source)?.threads_on(source)))
            .unwrap_or_default()
    }

    /// The threads on the selected rows of the pull request's diff, or the one selected in the
    /// comments tab.
    fn selected_threads(&self) -> Vec<&Thread> {
        if self.review_page() == Some(reviews::Tab::Comments) {
            return self.selected_item_thread().into_iter().collect();
        }
        let (Some(selection), Some(shown)) = (self.main.selection, &self.main.shown) else {
            return Vec::new();
        };
        let lines = shown.diff_lines();
        let runs = shown.selected_runs(selection);
        self.threads_under_review()
            .into_iter()
            .filter(|thread| {
                runs.iter().any(|run| {
                    let selected = lines.get(run.clone()).unwrap_or_default();
                    reviews::rows_of(thread, selected).is_some()
                })
            })
            .collect()
    }

    /// Reads the threads of the pull request's diff, from the top down, starting with the one that
    /// the gutter marks at the selection, or else with the next below it.
    pub(super) fn read_threads(&mut self) -> Vec<Effect> {
        let Some(pull_request) = self.reviews.list.selected().cloned() else {
            return vec![];
        };
        let (Some(selection), Some(shown)) = (self.main.selection, &self.main.shown) else {
            return vec![];
        };
        let lines = shown.diff_lines();
        let mut threads: Vec<_> = self
            .threads_under_review()
            .into_iter()
            .filter_map(|thread| Some((reviews::rows_of(thread, &lines)?, thread.clone())))
            .collect();
        let Some(last) = threads.len().checked_sub(1) else {
            return self.refuse(NO_COMMENTS);
        };
        threads.sort_by_key(|(rows, thread)| (rows.end, Reverse(thread.state())));
        let selected = selection.rows();
        let find = |is_it: &dyn Fn(&Range<usize>) -> bool| {
            threads.iter().position(|(rows, _)| is_it(rows))
        };
        let shown = find(&|rows| selected.contains(&(rows.end - 1)))
            .or_else(|| find(&|rows| rows.start < selected.end && selected.start < rows.end))
            .or_else(|| find(&|rows| selected.end <= rows.start))
            .unwrap_or(last);
        let threads: Vec<_> = threads.into_iter().map(|(_, thread)| thread).collect();
        let first = threads[shown].clone();
        self.open(Popup::Threads(ThreadReader {
            pull_request,
            threads,
            shown,
            offset: 0,
            before: self.main.place(),
        }));
        self.select_thread(&first)
    }

    /// Selects item `index` of the comments tab, or the last, and brings it into view.
    fn select_review_item(&mut self, index: usize) {
        self.reviews.select_item(index);
        let rows = view::review_item_rows(self, self.reviews.item_index());
        let page = self.page(PaneId::Main);
        self.reviews.offset = scrolling::scroll_into_view(self.reviews.offset, page, rows);
    }

    /// The thread selected in the comments tab.
    fn selected_item_thread(&self) -> Option<&Thread> {
        match self.reviews.selected_item()? {
            reviews::Item::Thread(thread) => Some(thread),
            reviews::Item::Remark(_) => None,
        }
    }

    fn reply_to_selected_item(&mut self) {
        if let Some(pull_request) = self.reviews.list.selected().cloned()
            && let Some(thread) = self.selected_item_thread().cloned()
        {
            self.reply(ThreadReader {
                pull_request,
                threads: vec![thread],
                shown: 0,
                offset: 0,
                before: self.main.place(),
            });
        }
    }

    /// Asks for a reply to the thread that `reader` shows.
    fn reply(&mut self, reader: ThreadReader) {
        if let Some(thread) = reader.thread() {
            let title = format!(
                "Reply on #{} · {}",
                reader.pull_request.summary.number,
                reviews::place_name(&thread.place)
            );
            self.write(title, Written::Reply(reader));
        }
    }

    pub(super) fn go_to_selected_item(&mut self) -> Vec<Effect> {
        let Some(thread) = self.selected_item_thread().cloned() else {
            return vec![];
        };
        self.reviews.going_to = Some(thread);
        self.go_to_thread()
    }

    /// Goes to the lines of the thread being gone to, reading more of the diff until it has them.
    pub(super) fn go_to_thread(&mut self) -> Vec<Effect> {
        let Some(thread) = self.reviews.going_to.take() else {
            return vec![];
        };
        // Until its commits are fetched, the pane shows nothing or the diff of another.
        let shown = self.main.shown.as_ref();
        let review = shown.and_then(|shown| self.under_review(&shown.diff.request.source));
        let (Some(shown), Some(review)) = (shown, review) else {
            self.reviews.going_to = Some(thread);
            return vec![];
        };
        if !review.numbers_lines_of(&shown.diff.request.source, &thread.place) {
            return self.refuse("Show all changes to see comments on deleted lines");
        }
        if reviews::rows_of(&thread, &shown.diff_lines()).is_some() {
            self.reviews.show_tab(reviews::Tab::Diff);
            return self.select_thread(&thread);
        }
        if shown.done {
            return self.refuse("The diff doesn't show the comment's lines");
        }
        self.reviews.going_to = Some(thread);
        vec![self.main.read_all()]
    }

    /// Selects the rows of the pull request's diff that `thread` is on.
    fn select_thread(&mut self, thread: &Thread) -> Vec<Effect> {
        let shown = self.main.shown.as_ref();
        let Some(rows) = shown.and_then(|shown| reviews::rows_of(thread, &shown.diff_lines()))
        else {
            return vec![];
        };
        self.move_selection(|_, _| {
            if rows.len() == 1 {
                Selection::line(rows.start)
            } else {
                selection::drag(rows.start, rows.end - 1)
            }
        })
    }

    /// The comments of the pending review on the selected rows, each with its thread.
    pub(super) fn selected_pending_comments(&self) -> Vec<(&Thread, &Comment)> {
        let threads = self.selected_threads().into_iter();
        threads
            .flat_map(|thread| thread.comments.iter().map(move |comment| (thread, comment)))
            .filter(|(_, comment)| comment.is_pending)
            .collect()
    }

    pub(super) fn delete_selected_comment(&mut self) {
        let Some(pull_request) = self.reviews.list.selected().cloned() else {
            return;
        };
        let comments = self.selected_pending_comments();
        if let [(_, comment)] = comments[..] {
            let comment = comment.clone();
            return self.confirm_deleting_comment(pull_request, comment);
        }
        let items = comments.into_iter().map(|(thread, comment)| {
            let place = reviews::place_name(&thread.place);
            let text = comment.body.lines().next().unwrap_or_default();
            let label = format!("{place}  {text}");
            let then = Chosen::DeleteComment {
                pull_request: pull_request.clone(),
                comment: comment.clone(),
            };
            (label, None, then)
        });
        let items: Vec<_> = items.collect();
        self.open_menu("Delete which pending comment?", items);
    }

    pub(super) fn confirm_deleting_comment(&mut self, pull_request: Reviewable, comment: Comment) {
        self.confirm(
            "Delete pending comment?",
            comment.body,
            Confirmed::DeleteComment {
                pull_request: Box::new(pull_request),
                id: comment.id,
            },
        );
    }

    pub(super) fn open_submit_review_menu(&mut self) {
        let Some(selected) = self.reviews.list.selected().cloned() else {
            return;
        };
        let title = format!(
            "Submit review of #{} ({} pending)",
            selected.summary.number, selected.pending
        );
        let items = [
            ("Comment", 'c', Verdict::Comment),
            ("Approve", 'a', Verdict::Approve),
            ("Request changes", 'r', Verdict::RequestChanges),
        ];
        self.open_menu(
            title,
            items.map(|(label, key, verdict)| {
                let then = Chosen::SubmitReview(selected.clone(), verdict);
                (label, Some(key), then)
            }),
        );
    }

    pub(super) fn load_merges(&mut self) -> Vec<Effect> {
        let Some(selected) = self.reviews.list.selected().cloned() else {
            return vec![];
        };
        self.statuses.start(LOADING_MERGES);
        vec![Effect::Core(Command::Review(ReviewCommand::LoadMerges(
            Box::new(selected),
        )))]
    }

    /// Asks which of `merges` to merge `pull_request` by, if there are several, or whether to have
    /// it go into another branch first, if it goes into that of a merged one.
    fn offer_merges(&mut self, pull_request: &Reviewable, merges: Vec<Merge>) {
        if let [merge] = &merges[..]
            && merge.base_merged.is_none()
        {
            return self.ask_to_merge(pull_request.clone(), merge.clone());
        }
        let listed = &self.reviews.list.items;
        let title = (merges.first()).map(|it| merging::merges_title(listed, pull_request, it));
        let items: Vec<_> = merging::merge_offers(listed, pull_request, merges)
            .into_iter()
            .filter_map(|(offer, change)| {
                let (key, then) = match change {
                    ReviewChange::ChangeBase(into) => {
                        ('b', Chosen::ChangeBase(pull_request.clone(), into))
                    }
                    ReviewChange::Merge(merge) => {
                        let key = match merge.method {
                            MergeMethod::Queue => 'q',
                            MergeMethod::Merge => 'm',
                            MergeMethod::Squash => 's',
                            MergeMethod::Rebase => 'r',
                        };
                        (key, Chosen::MergePullRequest(pull_request.clone(), merge))
                    }
                    _ => return None,
                };
                Some((offer.label, Some(key), then))
            })
            .collect();
        self.open_menu(title.unwrap_or_default(), items);
    }

    /// Asks whether to do `merge`.
    pub(super) fn ask_to_merge(&mut self, pull_request: Reviewable, merge: Merge) {
        let (offer, change) = merging::merge_offer(&self.reviews.list.items, &pull_request, merge);
        let Some(question) = offer.question else {
            return;
        };
        let ReviewChange::Merge(merge) = change else {
            return;
        };
        self.open(merge_question(question.title, pull_request, merge));
    }

    fn ask_to_turn_off_auto_merge(&mut self, pull_request: Reviewable, auto_merge: AutoMerge) {
        let (offer, change) = merging::turning_off_offer(auto_merge);
        let Some(question) = offer.question else {
            return;
        };
        self.confirm(
            question.title,
            question.detail,
            Confirmed::SendReview(Box::new(ReviewRequest {
                pull_request,
                change,
            })),
        );
    }

    /// Asks whether to put the selected pull request in a stack with those that it builds on.
    pub(super) fn load_stack_link(&mut self) -> Vec<Effect> {
        let list = &self.reviews.list;
        let Some(selected) = list.selected() else {
            return vec![];
        };
        let load = ReviewCommand::LoadStackLink {
            likely_below: reviews::likely_below(&list.items, selected),
            pull_request: Box::new(selected.clone()),
        };
        self.statuses.start(LOADING_STACK_LINK);
        vec![Effect::Core(Command::Review(load))]
    }

    pub(super) fn find_base_remotes(&mut self) -> Vec<Effect> {
        self.statuses.start(FINDING_BASE_REMOTES);
        vec![Effect::Core(Command::Review(
            ReviewCommand::FindBaseRemotes,
        ))]
    }

    pub(super) fn base_remotes_found(&mut self, found: Result<Vec<HostedRemote>, String>) {
        self.statuses.stop(FINDING_BASE_REMOTES);
        match found {
            Ok(remotes) => self.ask_for_base_remote(remotes),
            Err(why) => self.notice = Some(why),
        }
    }

    /// Asks whether to put `pull_request` in a stack as `link` says.
    pub(super) fn stack_link_loaded(
        &mut self,
        pull_request: Reviewable,
        link: Result<StackLink, String>,
    ) {
        self.statuses.stop(LOADING_STACK_LINK);
        let link = match link {
            Ok(link) => link,
            Err(why) => return self.alert(why),
        };
        let (offer, change) = merging::stacking_offer(link);
        let Some(question) = offer.question else {
            return;
        };
        self.confirm(
            question.title,
            merging::STACKING_PROMPT,
            Confirmed::SendReview(Box::new(ReviewRequest {
                pull_request,
                change,
            })),
        );
    }

    pub(super) fn reviewed(
        &mut self,
        request: &ReviewRequest,
        result: Result<(), String>,
    ) -> Vec<Effect> {
        self.statuses.stop(SENDING);
        let written = self
            .sending_reviews
            .iter()
            .position(|(sent, _)| sent == request)
            .map(|index| self.sending_reviews.remove(index).1);
        if let Err(error) = result {
            if let Some(written) = written {
                self.open(Popup::TextBox(TextBox {
                    failed: Some(error),
                    ..written
                }));
            } else {
                self.alert(error);
            }
            return vec![];
        }
        let mut effects = Vec::new();
        if let ReviewChange::Merge(merge) = &request.change
            && merge.is_immediate()
        {
            let pull_request = &request.pull_request;
            let merged = merge.numbers(pull_request);
            self.reviews.await_retargeting(pull_request, &merged);
            // Before the list loads without it, which would close them as if someone else merged
            // it.
            if self.reviews.close_files_of(&pull_request.id) {
                effects.extend(self.show_selected_diff());
            }
        }
        // The newest status shows, so the toast comes after the one for loading.
        effects.extend(self.load_reviews());
        effects.push(self.toast(merging::done(request), status::Kind::Toast));
        effects
    }

    /// A key while comments are read: scrolling, showing the next thread, replying to the one
    /// shown, or closing them.
    pub(super) fn threads_key(&mut self, key: &Key) -> Vec<Effect> {
        let Some(Popup::Threads(reader)) = self.popups.shown() else {
            return vec![];
        };
        let Some(thread) = reader.thread() else {
            return vec![];
        };
        if self.config.keybinding.main.comment.contains(key) {
            let reader = reader.clone();
            self.reply(reader);
            return vec![];
        }
        let (page, rows) = view::thread_page_and_rows(self.body_area(), thread, self.look());
        let keys = &self.config.keybinding.universal;
        let Some(Popup::Threads(reader)) = self.popups.shown_mut() else {
            return vec![];
        };
        let Some(scroll) = Scroll::by_key(keys, key, page) else {
            let last = reader.threads.len() - 1;
            let shown = if keys.prev_block.contains(key) {
                reader.shown.saturating_sub(1)
            } else if keys.next_block.contains(key) {
                (reader.shown + 1).min(last)
            } else {
                if keys.return_.contains(key) || keys.confirm.contains(key) {
                    self.main.go_back(reader.before);
                    self.popups.close();
                }
                return vec![];
            };
            if shown == reader.shown {
                return vec![];
            }
            reader.shown = shown;
            reader.offset = 0;
            let thread = reader.threads[shown].clone();
            return self.select_thread(&thread);
        };
        reader.offset = scroll.apply(reader.offset, page, rows);
        vec![]
    }

    pub(super) fn send_review(&mut self, request: ReviewRequest) -> Vec<Effect> {
        self.statuses.start(SENDING);
        vec![Effect::Core(Command::Review(ReviewCommand::Submit(
            Box::new(request),
        )))]
    }

    /// Renders the selected pull request's diff in the main pane, as GitHub shows it, once its
    /// commits are here: of the selected one of its files, if they are open.
    pub(super) fn show_selected_review(&mut self) -> Vec<Effect> {
        self.reviews.update_tab();
        let renderer = self.rendering_renderer();
        let range = self.reviews.review().and_then(Review::source);
        // The root item stands for the whole diff, which opens with its stat.
        let limit = self
            .reviews
            .files()
            .zip(self.focused_node())
            .filter(|(files, node)| node.path() != "." || files.tree.hides_files())
            .map(|(files, node)| (node.path().to_owned(), files.tree.diff_paths(node)));
        let (path, paths) = limit.unwrap_or_default();
        let shown = range.map(|range| (path, paths, range));
        let mut effects = self.show_in_main(shown, renderer);
        if let Some(review) = self.reviews.review() {
            if let Some(error) = review.merge_base_error() {
                self.notice = Some(error.to_owned());
            }
            self.main.loading |= review.awaits_changes();
        }
        effects.extend(self.reviews.find_start().map(Effect::Core));
        effects.extend(self.fetch_for_review());
        effects.extend(self.load_review_threads());
        effects.extend(self.load_review_files());
        effects
    }

    fn fetch_for_review(&mut self) -> Option<Effect> {
        self.reviews.start_fetching().map(Effect::Core)
    }

    pub(super) fn review_conflicts_loaded(
        &mut self,
        tips: &reviews::Commits,
        files: Result<BTreeSet<BString>, String>,
    ) -> Vec<Effect> {
        let files = files.map_err(|error| self.notice = Some(error)).ok();
        self.reviews.conflicts_loaded(tips, files);
        if self.is_reviewing() {
            return Vec::from_iter(self.fetch_for_review());
        }
        vec![]
    }

    pub(super) fn step_through_review(&mut self, to: Navigation) {
        let selected = self.reviews.item_index();
        self.select_review_item(match to {
            Navigation::PrevItem => selected.saturating_sub(1),
            Navigation::NextItem => selected + 1,
            Navigation::Select(Move::Top) => 0,
            _ => usize::MAX,
        });
    }

    pub(super) fn scroll_review_page(&mut self, to: Navigation) -> Vec<Effect> {
        let Some(scroll) = to.scroll(self.page(PaneId::Main)) else {
            return vec![];
        };
        self.scroll(PaneId::Main, scroll)
    }

    pub(super) fn open_review_files(&mut self) -> Vec<Effect> {
        self.reviews.open_files(self.commit_tree_options());
        self.list_review_commits();
        self.show_in_order(View::ReviewFiles)
    }

    pub(super) fn review_threads_loaded(
        &mut self,
        id: &str,
        threads: Result<Threads, String>,
    ) -> Vec<Effect> {
        if let Err(error) = &threads {
            self.notice = Some(error.clone());
        }
        self.reviews.threads_loaded(id, threads);
        if self.is_reviewing() {
            return self.load_review_threads();
        }
        vec![]
    }

    pub(super) fn comment_deleted(&mut self, result: Result<(), String>) -> Vec<Effect> {
        self.statuses.stop(DELETING);
        if let Err(error) = result {
            self.alert(error);
        }
        // It may be gone already, or submitted.
        self.load_reviews()
    }

    pub(super) fn merges_loaded(
        &mut self,
        pull_request: Reviewable,
        merges: Result<MergeOffer, String>,
    ) -> Vec<Effect> {
        self.statuses.stop(LOADING_MERGES);
        match merges {
            Ok(MergeOffer::Ways(merges)) => {
                let listed = &self.reviews.list.items;
                let has_moved = (merges.first())
                    .is_some_and(|merge| merging::has_moved(listed, &pull_request, merge));
                self.offer_merges(&pull_request, merges);
                if has_moved {
                    return self.recheck_reviews();
                }
            }
            Ok(MergeOffer::TurnOffAutoMerge(auto_merge)) => {
                self.ask_to_turn_off_auto_merge(pull_request, auto_merge);
            }
            Err(error) => self.alert(error),
        }
        vec![]
    }

    pub(super) fn viewed_files_loaded(
        &mut self,
        id: &str,
        viewed: Result<BTreeMap<String, ViewedState>, String>,
    ) -> Vec<Effect> {
        if let Err(error) = &viewed {
            self.notice = Some(error.clone());
        }
        let review = self.reviews.review_mut(id);
        let load = review.and_then(|review| review.viewed_loaded(viewed.ok()));
        let mut effects: Vec<_> = load.into_iter().map(Effect::Core).collect();
        effects.extend(self.load_review_files());
        effects
    }

    pub(super) fn marked_viewed(
        &mut self,
        id: &str,
        marks: usize,
        result: Result<(), String>,
    ) -> Vec<Effect> {
        for _ in 0..marks {
            self.statuses.stop(SAVING_VIEWED);
        }
        let review = self.reviews.review_mut(id);
        let load = review.and_then(|review| review.marked(marks, result.is_ok()));
        if let Err(error) = result {
            self.alert(error);
        }
        load.into_iter().map(Effect::Core).collect()
    }

    pub(super) fn pull_requests_keys(&self) -> Vec<ViewKey<'_>> {
        let keys = &self.config.keybinding;
        let mut view_keys = vec![(
            &keys.universal.go_into,
            Action::Review(ReviewAction::Open),
            Some("Review"),
        )];
        view_keys.extend(self.pull_request_keys());
        let list = &self.reviews.list;
        let can_stack = (list.selected()).is_some_and(|it| reviews::can_stack(&list.items, it));
        view_keys.push((
            &keys.branches.stack_pull_request,
            Action::PullRequest(PullRequestAction::Stack),
            can_stack.then_some("Stack"),
        ));
        view_keys.push((
            &keys.branches.select_base_repository,
            Action::PullRequest(PullRequestAction::SelectBaseRepository),
            (self.remotes.items.len() > 1).then_some("Base repository"),
        ));
        view_keys
    }

    /// The keys acting on the pull request selected or under review.
    fn pull_request_keys(&self) -> [ViewKey<'_>; 4] {
        let keys = &self.config.keybinding.branches;
        [
            (
                &keys.submit_review,
                Action::Review(ReviewAction::Submit),
                Some("Submit review"),
            ),
            (
                &keys.merge_pull_request,
                Action::PullRequest(PullRequestAction::Merge),
                Some("Merge"),
            ),
            (
                &keys.open_pull_request_in_browser,
                Action::PullRequest(PullRequestAction::Open),
                Some("Open in browser"),
            ),
            (
                &keys.show_changes_since,
                Action::Review(ReviewAction::ChangesSince),
                Some("Changes since"),
            ),
        ]
    }

    pub(super) fn review_commits_keys(&self) -> Vec<ViewKey<'_>> {
        let mut view_keys = self.listed_commits_keys(Action::Navigate(Navigation::CloseFiles));
        view_keys.push((
            &self.config.keybinding.branches.open_pull_request_in_browser,
            Action::PullRequest(PullRequestAction::Open),
            None,
        ));
        view_keys
    }

    pub(super) fn review_files_keys(&self) -> Vec<ViewKey<'_>> {
        let keys = &self.config.keybinding;
        let universal = &keys.universal;
        let mut view_keys = vec![
            (
                &universal.select,
                Action::Review(ReviewAction::ToggleViewed),
                Some("Toggle viewed"),
            ),
            (
                &keys.branches.next_unviewed_file,
                Action::Review(ReviewAction::NextUnviewed),
                Some("Next unviewed"),
            ),
            (
                &keys.files.toggle_tree_view,
                Action::File(FileAction::ToggleTreeView),
                self.describe(Action::File(FileAction::ToggleTreeView)),
            ),
        ];
        view_keys.extend(self.pull_request_keys());
        view_keys.extend([
            (
                &universal.copy_to_clipboard,
                Action::Copy(CopyAction::Selected),
                None,
            ),
            (
                &keys.files.copy_file_info_to_clipboard,
                Action::Copy(CopyAction::FileMenu),
                None,
            ),
            (
                &universal.return_,
                Action::Navigate(Navigation::CloseFiles),
                None,
            ),
        ]);
        view_keys.extend(self.tree_keys());
        view_keys
    }

    /// The keys of `tab`, shown in place of a pull request's diff.
    pub(super) fn review_page_keys(&self, tab: reviews::Tab) -> Vec<ViewKey<'_>> {
        let keys = &self.config.keybinding;
        let universal = &keys.universal;
        let of_comments = [
            (
                &keys.main.comment,
                Action::Review(ReviewAction::Comment),
                Some("Reply"),
            ),
            (
                &universal.go_into,
                Action::Review(ReviewAction::GoToComment),
                Some("Go to lines"),
            ),
            (
                &universal.remove,
                Action::Review(ReviewAction::DeleteComment),
                Some("Delete comment"),
            ),
        ];
        of_comments
            .into_iter()
            .filter(|_| tab == reviews::Tab::Comments)
            .chain([
                (
                    &universal.next_tab,
                    Action::Navigate(Navigation::NextTab),
                    Some("Next tab"),
                ),
                (
                    &universal.prev_tab,
                    Action::Navigate(Navigation::PrevTab),
                    None,
                ),
            ])
            .chain(self.pull_request_keys())
            .collect()
    }
}

/// Asks whether to do `merge`, showing the message of the commit that it makes, if it has one.
pub(super) fn merge_question(title: String, pull_request: Reviewable, merge: Merge) -> Popup {
    let prompt = (merge.message.as_ref()).map_or_else(
        || merging::merge_prompt(&pull_request, &merge),
        merging::message_text,
    );
    let request = ReviewRequest {
        pull_request,
        change: ReviewChange::Merge(merge),
    };
    Popup::confirm(title, prompt, Confirmed::SendReview(Box::new(request)))
}

#[cfg(test)]
mod tests;

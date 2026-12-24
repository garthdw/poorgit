//! Reviewing one pull request: what its files, threads and marks are as they load, and what
//! sending a comment or a mark asks of the session.

use std::collections::BTreeMap;
use std::ops::{Range, RangeInclusive};

#[cfg(feature = "agents")]
use poorgit_diff::FileLines;
use poorgit_filetree::{FileTree, Node};
use poorgit_git::File;
use poorgit_git::bstr::{BString, ByteSlice};
use poorgit_hosting::pull_request::{
    ReviewChange, ReviewRequest, Reviewable, Thread, Threads, Verdict, ViewedState,
};

#[cfg(feature = "agents")]
use crate::reviews::place_name;
use crate::reviews::{Commits, place_of, rows_of};
use crate::{Command, ShownDiff, Source};

/// A pull request being reviewed: what is known of it, and what may be asked for next.
#[derive(Debug)]
pub struct Review {
    pub pull_request: Reviewable,
    pub commits: Commits,
    /// Where the diff of `commits` starts, once they are fetched, or why that can't be found.
    merge_base: Option<Result<String, String>>,
    pub threads: Option<Threads>,
    viewed: Option<BTreeMap<String, ViewedState>>,
    /// How many marks are being sent. What is loaded meanwhile may lack them.
    marking: usize,
    /// Whether `viewed` is to be loaded, as it is out of date, or may be.
    wants_viewed: bool,
    is_loading_viewed: bool,
    /// The commits whose files are listed, which `commits` move on from before theirs are.
    pub listed: Option<Commits>,
}

impl Review {
    pub fn new(pull_request: Reviewable, remote: String) -> Self {
        Self {
            commits: Commits {
                remote,
                base: pull_request.base.clone(),
                head: pull_request.head.clone(),
            },
            pull_request,
            merge_base: None,
            threads: None,
            viewed: None,
            marking: 0,
            wants_viewed: true,
            is_loading_viewed: false,
            listed: None,
        }
    }

    /// Takes the same pull request as it is now, keeping what is known until it is loaded again.
    /// New commits take marks off the files they change.
    pub fn reopen(&mut self, pull_request: Reviewable, remote: String) {
        let now = Self::new(pull_request, remote);
        self.wants_viewed |= now.commits.head != self.commits.head;
        self.pull_request = now.pull_request;
        self.merge_base.take_if(|_| now.commits != self.commits);
        self.commits = now.commits;
    }

    /// Takes where the diff of `commits` starts, unless others are wanted by now, and says whether
    /// it did.
    pub fn fetched(&mut self, commits: &Commits, merge_base: Result<String, String>) -> bool {
        let is_wanted = self.commits == *commits;
        if is_wanted {
            self.merge_base = Some(merge_base);
        }
        is_wanted
    }

    /// Whether to fetch the commits, as where the diff starts isn't known, nor why it can't be.
    pub fn wants_commits(&self) -> bool {
        self.merge_base.is_none()
    }

    /// Why where the diff starts can't be found.
    pub fn merge_base_error(&self) -> Option<&str> {
        self.merge_base.as_ref()?.as_ref().err().map(String::as_str)
    }

    /// Has the commits fetched again, if that failed.
    pub fn retry_commits(&mut self) {
        self.merge_base.take_if(|merge_base| merge_base.is_err());
    }

    fn merge_base(&self) -> Option<&String> {
        self.merge_base.as_ref()?.as_ref().ok()
    }

    /// The whole diff, once the commits are fetched.
    pub fn source(&self) -> Option<Source> {
        Some(Source::CommitRange {
            first: self.commits.base.clone(),
            parent: Some(self.merge_base()?.clone()),
            last: self.commits.head.clone(),
        })
    }

    /// Lists the files, once the commits are fetched.
    pub fn load_files(&self) -> Option<Command> {
        Some(Command::LoadReviewFiles {
            commits: self.commits.clone(),
            merge_base: self.merge_base()?.clone(),
        })
    }

    pub fn name(&self) -> String {
        let summary = &self.pull_request.summary;
        format!(
            "pull request #{} ({})",
            summary.number, summary.head_ref_name
        )
    }

    /// Whether the user has viewed all of `files`, such as a directory's, or if any changed since,
    /// that. None while it isn't known.
    pub fn viewed<'a>(&self, files: impl IntoIterator<Item = &'a File>) -> Option<ViewedState> {
        let viewed = self.viewed.as_ref()?;
        files
            .into_iter()
            .filter_map(|file| viewed.get(file.path.to_str().ok()?).copied())
            .max()
    }

    /// How many of `files` the user has viewed, and of how many that can be, once that is known.
    pub fn viewed_count<'a>(
        &self,
        files: impl IntoIterator<Item = &'a File>,
    ) -> Option<(usize, usize)> {
        self.viewed.as_ref()?;
        let files = files.into_iter();
        let states: Vec<_> = files.filter_map(|file| self.viewed([file])).collect();
        let viewed = states.iter().filter(|&&state| state == ViewedState::Viewed);
        Some((viewed.count(), states.len()))
    }

    /// The path of the next file of `tree` that the user has yet to view as it is now, after the
    /// file `from`, or from the first in the directory `from`, and starting again after the last.
    /// Generated files come once no other is left.
    pub fn next_to_view(&self, tree: &FileTree, from: Option<&Node>) -> Option<BString> {
        let files: Vec<_> = tree.root().files().collect();
        let start = from
            .and_then(|node| {
                let first = node.files().next()?;
                let index = files.iter().position(|file| file.path == first.path)?;
                Some(index + usize::from(node.is_file()))
            })
            .unwrap_or_default();
        let files = files.iter().cycle().skip(start).take(files.len());
        let unviewed = files.filter(|file| {
            self.viewed([**file])
                .is_some_and(|state| state != ViewedState::Viewed)
        });
        // Of several least ones, it gives the first.
        let next = unviewed.min_by_key(|file| file.is_generated);
        next.map(|file| file.path.clone())
    }

    /// Marks `files` as viewed, or if they all are, as not, and says which, or why it can't.
    pub fn toggle_viewed(&mut self, files: Vec<&File>) -> Result<(Command, bool), String> {
        let is_viewed = self.viewed(files.iter().copied()) != Some(ViewedState::Viewed);
        Ok((self.mark(files, is_viewed)?, is_viewed))
    }

    /// Marks `files` at once, and gives the command that marks them on the hosting service, which
    /// marks them as they are at the head: the user must have been shown those.
    pub fn mark<'a>(
        &mut self,
        files: impl IntoIterator<Item = &'a File>,
        is_viewed: bool,
    ) -> Result<Command, String> {
        if self.listed.as_ref() != Some(&self.commits) {
            return Err("The pull request's latest files are still being loaded".into());
        }
        let viewed = self
            .viewed
            .as_mut()
            .ok_or("Which files you have viewed is still being loaded")?;
        let state = if is_viewed {
            ViewedState::Viewed
        } else {
            ViewedState::Unviewed
        };
        let paths: Vec<_> = files
            .into_iter()
            .map(|file| file.path.to_string())
            .filter(|path| viewed.get(path).is_some_and(|known| *known != state))
            .collect();
        if paths.is_empty() {
            return Err("The pull request doesn't list this file, so it can't be marked".into());
        }
        viewed.extend(paths.iter().map(|path| (path.clone(), state)));
        self.marking += 1;
        // What is being loaded may be from before the mark.
        self.wants_viewed |= self.is_loading_viewed;
        Ok(Command::MarkViewed {
            pull_request: Box::new(self.pull_request.clone()),
            paths,
            viewed: is_viewed,
        })
    }

    /// Takes that a mark was sent, or couldn't be, so that what is so has to be loaded.
    pub fn marked(&mut self, succeeded: bool) -> Option<Command> {
        self.marking = self.marking.saturating_sub(1);
        self.wants_viewed |= !succeeded;
        self.load_viewed_if_wanted()
    }

    /// Asks which files are viewed, or has it asked once the marks on their way are made, which the
    /// answer might lack.
    pub fn load_viewed(&mut self) -> Option<Command> {
        self.want_viewed();
        self.load_viewed_if_wanted()
    }

    /// Notes that which files are viewed may have changed, for `load_viewed_if_wanted`.
    pub fn want_viewed(&mut self) {
        self.wants_viewed = true;
    }

    pub fn load_viewed_if_wanted(&mut self) -> Option<Command> {
        if !self.wants_viewed || self.is_loading_viewed || self.marking > 0 {
            return None;
        }
        self.wants_viewed = false;
        self.is_loading_viewed = true;
        Some(Command::LoadViewedFiles(Box::new(
            self.pull_request.clone(),
        )))
    }

    /// Takes which files are viewed, or asks again if they may lack a mark made since. The last
    /// ones stay if they couldn't be loaded.
    pub fn viewed_loaded(
        &mut self,
        viewed: Option<BTreeMap<String, ViewedState>>,
    ) -> Option<Command> {
        self.is_loading_viewed = false;
        if !self.wants_viewed && viewed.is_some() {
            self.viewed = viewed;
        }
        self.load_viewed_if_wanted()
    }

    #[cfg(feature = "agents")]
    fn thread(&self, id: &str) -> Result<&Thread, String> {
        let threads = self.threads.iter().flat_map(|threads| &threads.threads);
        threads
            .into_iter()
            .find(|thread| thread.id == id)
            .ok_or_else(|| "The comment is no longer there".into())
    }

    /// The rows of `shown` that each thread is on, by its ID, if it is the diff of this pull
    /// request and the threads are of the same commit.
    pub fn thread_rows(&self, shown: &ShownDiff) -> Vec<(&str, Range<usize>)> {
        if !self.is_shown(shown) {
            return Vec::new();
        }
        let threads = self.threads_at_head().iter();
        threads
            .filter_map(|thread| {
                let rows = rows_of(thread, shown.lines())?;
                Some((thread.id.as_str(), rows))
            })
            .collect()
    }

    /// The threads on the diff, if those known are of the same commit.
    pub fn threads_at_head(&self) -> &[Thread] {
        match &self.threads {
            Some(threads) if threads.head == self.pull_request.head => &threads.threads,
            _ => &[],
        }
    }

    /// Whether `source` is the diff of this pull request, or of some of its files.
    pub fn is_diff(&self, source: &Source) -> bool {
        matches!(source, Source::CommitRange { last, .. } if *last == self.pull_request.head)
    }

    /// Whether `shown` is the diff of this pull request, or of some of its files, rather than of
    /// its last commit.
    fn is_shown(&self, shown: &ShownDiff) -> bool {
        let is_named = || {
            let commits = shown.commits().filter(|_| shown.name.is_some());
            commits.is_some_and(|(hash, _)| hash == self.pull_request.head)
        };
        self.is_diff(&shown.request.source) || is_named()
    }

    /// The lines of `shown` that thread `id` is on, and its comments for an agent to address, after
    /// the user's own `text`. One whose lines have changed, or aren't read yet, stands for its file.
    #[cfg(feature = "agents")]
    pub fn thread_for_agent(
        &self,
        id: &str,
        shown: &ShownDiff,
        text: &str,
    ) -> Result<(Vec<FileLines>, String), String> {
        if !self.is_shown(shown) {
            return Err("The diff shown isn't the pull request's".into());
        }
        let thread = self.thread(id)?;
        let lines = rows_of(thread, shown.lines()).and_then(|rows| shown.lines().get(rows));
        let lines = lines.map(|lines| FileLines::of(lines.iter().flatten()));
        let lines = lines.unwrap_or_else(|| {
            vec![FileLines {
                path: thread.place.path.clone(),
                ..FileLines::default()
            }]
        });
        Ok((lines, thread_text(thread, text)))
    }

    fn change(&self, change: ReviewChange) -> Command {
        Command::Review(Box::new(ReviewRequest {
            pull_request: self.pull_request.clone(),
            change,
        }))
    }

    /// Comments on `rows` of `shown` in the pending review.
    pub fn comment(
        &self,
        shown: &ShownDiff,
        rows: RangeInclusive<usize>,
        body: String,
    ) -> Result<Command, String> {
        if !self.is_shown(shown) {
            return Err("The diff shown isn't the pull request's".into());
        }
        let place = place_of(&shown.lines_of(rows), false)?;
        Ok(self.change(ReviewChange::Comment { place, body }))
    }

    pub fn reply(&self, thread: String, body: String) -> Command {
        self.change(ReviewChange::Reply { thread, body })
    }

    pub fn submit(&self, verdict: Verdict, summary: String) -> Command {
        self.change(ReviewChange::Submit { verdict, summary })
    }
}

/// The comments of `thread` quoted, for an agent to tell them from the user's own `text`.
#[cfg(feature = "agents")]
fn thread_text(thread: &Thread, text: &str) -> String {
    let mut quoted = format!(
        "{}\n\nThe review comment is on {}:",
        if text.trim().is_empty() {
            "Address this review comment."
        } else {
            text.trim()
        },
        place_name(&thread.place),
    );
    for comment in &thread.comments {
        let author = match comment.author.as_str() {
            "" => "someone",
            author => author,
        };
        quoted.push_str(&format!("\n\n{author} wrote:"));
        for line in comment.body.lines() {
            quoted.push_str(format!("\n> {line}").trim_end());
        }
    }
    quoted
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use poorgit_filetree::Options;
    use poorgit_git::DiffSide;
    use poorgit_hosting::pull_request::{self, Comment, Place, PullRequest, State};
    use poorgit_hosting::{HostedRepo, Provider};
    use poorgit_renderer::Update;
    use pretty_assertions::assert_eq;

    use super::*;
    use crate::DiffRequest;

    const DIFF: [&str; 9] = [
        "diff --git a/a.rs b/a.rs",
        "index 1..2 100644",
        "--- a/a.rs",
        "+++ b/a.rs",
        "@@ -1,3 +1,3 @@",
        " one",
        "-two",
        "+2",
        " three",
    ];

    fn file(path: &str) -> File {
        File {
            path: path.into(),
            previous_path: None,
            short_status: *b" M",
            conflict_marker_size: poorgit_git::MARKER_SIZE,
            is_generated: false,
        }
    }

    fn rendering(source: Source, range_name: Option<&str>) -> ShownDiff {
        let request = DiffRequest {
            path: BString::default(),
            paths: Arc::from([]),
            source,
            renderer: None,
            columns: 80,
            rows: 40,
            context: 3,
            ignore_whitespace: false,
            in_order: false,
            hides_generated: None,
        };
        let mut rendering = ShownDiff::new(request, range_name.map(str::to_owned));
        // As a renderer gives them, a part at a time.
        let (first, rest) = DIFF.split_at(6);
        for (from, rows) in [(0, first), (6, rest)] {
            rendering.update(&Update {
                from,
                rows: rows.iter().map(|&row| row.into()).collect(),
                images: Vec::new(),
                done: from > 0,
            });
        }
        rendering
    }

    fn review_rendering() -> ShownDiff {
        let source = Source::CommitFile {
            hash: "head".into(),
            parent: Some("start".into()),
        };
        rendering(source, Some("pull request #7 (topic)"))
    }

    fn review() -> Review {
        let pull_request = Reviewable {
            repo: HostedRepo {
                provider: Provider::GitHub,
                web_domain: "github.com".into(),
                owner: "me".into(),
                name: "repo".into(),
                url: "https://github.com/me/repo".into(),
            },
            id: "PR".into(),
            summary: PullRequest {
                head_ref_name: "topic".into(),
                head_owner: "me".into(),
                number: 7,
                title: "Topic".into(),
                state: State::Open,
                checks: None,
                url: String::new(),
                provider: Provider::GitHub,
            },
            author: "me".into(),
            body: String::new(),
            base_ref_name: "main".into(),
            based_on: None,
            stack: None,
            base: "base".into(),
            conflicts: Some(false),
            auto_merge: false,
            head: "head".into(),
            pending: 0,
        };
        let mut review = Review::new(pull_request, "origin".into());
        let thread = |id: &str, line, is_outdated| Thread {
            id: id.into(),
            place: Place {
                path: "a.rs".into(),
                lines: Some((line, line)),
            },
            is_outdated,
            code: String::new(),
            is_resolved: false,
            comments: vec![Comment {
                id: String::new(),
                author: "you".into(),
                created: 0,
                body: "Why?\nReally".into(),
                is_pending: false,
            }],
        };
        review.threads = Some(Threads {
            head: "head".into(),
            threads: vec![
                thread("deleted", pull_request::DiffLine::Old(2), false),
                thread("added", pull_request::DiffLine::New(2), false),
                thread("outdated", pull_request::DiffLine::New(3), true),
            ],
            remarks: Vec::new(),
        });
        review
    }

    #[test]
    fn knows_where_its_diff_starts_until_its_commits_change() {
        let mut review = review();
        let commits = review.commits.clone();
        let others = Commits {
            head: "older".into(),
            ..commits.clone()
        };
        assert!(!review.fetched(&others, Ok("start".into())));
        assert!(review.wants_commits());
        assert!(review.fetched(&commits, Err("offline".into())));
        assert_eq!(review.merge_base_error(), Some("offline"));
        assert!(!review.wants_commits(), "until it is retried");
        review.retry_commits();
        assert!(review.wants_commits());
        assert_eq!(review.load_files(), None);

        review.fetched(&commits, Ok("start".into()));
        review.retry_commits();
        let same = review.pull_request.clone();
        review.reopen(same.clone(), "origin".into());
        assert_eq!(
            review.source().and_then(|source| source.range()),
            Some((Some("start".into()), "head".into()))
        );
        let pushed = Reviewable {
            head: "newer".into(),
            ..same
        };
        review.reopen(pushed, "origin".into());
        assert!(review.wants_commits());
        assert_eq!(review.source(), None);
    }

    #[test]
    fn places_threads_only_on_their_pull_requests_diff() {
        let review = review();
        assert_eq!(
            review.thread_rows(&review_rendering()),
            [("deleted", 6..7), ("added", 7..8)]
        );
        let range = |last: &str| Source::CommitRange {
            first: "base".into(),
            parent: Some("start".into()),
            last: last.into(),
        };
        let whole = rendering(range("head"), None);
        assert_eq!(review.thread_rows(&whole).len(), 2);
        let last_commit = Source::CommitFile {
            hash: "head".into(),
            parent: None,
        };
        for other in [
            Source::Side(DiffSide::Unstaged),
            range("older"),
            last_commit,
        ] {
            assert_eq!(review.thread_rows(&rendering(other, None)), []);
        }
    }

    #[test]
    fn comments_in_a_review_on_the_lines_of_the_rows() -> Result<(), String> {
        let review = review();
        let command = review.comment(&review_rendering(), 6..=7, "Why?".into())?;
        let Command::Review(request) = command else {
            return Err("not a review".into());
        };
        let lines = (
            pull_request::DiffLine::Old(2),
            pull_request::DiffLine::New(2),
        );
        assert_eq!(
            request.change,
            ReviewChange::Comment {
                place: Place {
                    path: "a.rs".into(),
                    lines: Some(lines),
                },
                body: "Why?".into(),
            }
        );
        let unstaged = rendering(Source::Side(DiffSide::Unstaged), None);
        assert!(review.comment(&unstaged, 6..=7, "Why?".into()).is_err());
        Ok(())
    }

    #[test]
    fn asks_again_for_viewed_files_that_may_lack_a_mark() -> Result<(), String> {
        let files = [file("a.rs")];
        let mut review = review();
        review.listed = Some(review.commits.clone());
        let unviewed = || BTreeMap::from([("a.rs".to_owned(), ViewedState::Unviewed)]);
        assert!(review.mark(&files, true).is_err(), "not loaded yet");
        review.load_viewed();
        assert!(review.viewed_loaded(Some(unviewed())).is_none());
        review.load_viewed();
        review.mark(&files, true)?;
        assert_eq!(review.viewed(&files), Some(ViewedState::Viewed));
        assert!(review.viewed_loaded(Some(unviewed())).is_none());
        assert_eq!(review.viewed(&files), Some(ViewedState::Viewed));
        assert!(matches!(
            review.marked(true),
            Some(Command::LoadViewedFiles(_))
        ));

        review.viewed_loaded(Some(unviewed()));
        review.mark(&files, true)?;
        assert!(review.load_viewed().is_none(), "a mark is on its way");
        assert!(matches!(
            review.marked(true),
            Some(Command::LoadViewedFiles(_))
        ));
        Ok(())
    }

    #[test]
    fn asks_for_viewed_files_once_at_a_time_and_again_for_new_commits() {
        let mut review = review();
        assert!(review.load_viewed().is_some());
        assert!(review.load_viewed().is_none(), "one is on its way");
        assert!(review.viewed_loaded(None).is_some(), "asked for since");
        assert!(review.viewed_loaded(None).is_none(), "it failed");

        let unmoved = review.pull_request.clone();
        review.reopen(unmoved.clone(), "origin".into());
        assert!(review.load_viewed_if_wanted().is_none());
        let newer = Reviewable {
            head: "newer".into(),
            ..unmoved
        };
        review.reopen(newer, "origin".into());
        assert!(review.load_viewed_if_wanted().is_some());
    }

    #[test]
    fn finds_the_next_file_to_view_round_again_from_the_top() {
        let mut review = review();
        let mut tree = FileTree::new(Options::default());
        tree.set_files(["a/one", "a/two", "b", "unlisted"].map(file).to_vec());
        let next = |review: &Review, from: Option<&str>| {
            let from = from.and_then(|path| tree.node_at(path.into()));
            let next = review.next_to_view(&tree, from);
            next.map(|path| path.to_string())
        };
        assert_eq!(next(&review, None), None, "not loaded yet");
        let states = [
            ("a/one", ViewedState::Unviewed),
            ("a/two", ViewedState::Viewed),
            ("b", ViewedState::ChangedSince),
        ];
        let viewed = states.map(|(path, state)| (path.to_owned(), state));
        review.load_viewed();
        review.viewed_loaded(Some(viewed.into()));
        assert_eq!(review.viewed_count(tree.files()), Some((1, 3)));
        for (from, expected) in [
            (None, "a/one"),
            (Some("a"), "a/one"),
            (Some("a/one"), "b"),
            (Some("b"), "a/one"),
        ] {
            assert_eq!(next(&review, from).as_deref(), Some(expected), "{from:?}");
        }
    }

    #[test]
    fn leaves_generated_files_to_view_until_no_other_is_left() {
        let mut review = review();
        let files = ["a.lock", "b.rs", "c.lock", "d.rs"].map(|path| File {
            is_generated: path.ends_with("lock"),
            ..file(path)
        });
        let mut tree = FileTree::new(Options::default());
        tree.set_files(files.to_vec());
        let mut states: BTreeMap<_, _> = files
            .iter()
            .map(|file| (file.path.to_string(), ViewedState::Unviewed))
            .collect();
        let mut from = None;
        for expected in ["b.rs", "d.rs", "a.lock", "c.lock"] {
            review.load_viewed();
            review.viewed_loaded(Some(states.clone()));
            let next = review.next_to_view(&tree, from);
            assert_eq!(next, Some(expected.into()));
            states.insert(expected.to_owned(), ViewedState::Viewed);
            from = tree.node_at(expected.into());
        }
    }

    #[test]
    fn marks_no_file_viewed_at_a_head_whose_files_arent_listed() -> Result<(), String> {
        let files = [file("a.rs")];
        let mut review = review();
        review.listed = Some(review.commits.clone());
        review.load_viewed();
        let unviewed = BTreeMap::from([("a.rs".to_owned(), ViewedState::Unviewed)]);
        review.viewed_loaded(Some(unviewed));
        let newer = Reviewable {
            head: "newer".into(),
            ..review.pull_request.clone()
        };
        review.reopen(newer, "origin".into());
        assert!(review.mark(&files, true).is_err());
        Ok(())
    }
}

//! Reviewing one pull request: what its files, threads and marks are as they load, and what
//! sending a comment or a mark asks of the session.

use std::collections::{BTreeMap, BTreeSet};
use std::ops::{Range, RangeInclusive};

use poorgit_diff::DiffLine as Shown;
#[cfg(feature = "agents")]
use poorgit_diff::FileLines;
use poorgit_filetree::{FileTree, Node};
use poorgit_git::bstr::{BString, ByteSlice};
use poorgit_git::{Commit, File, short_hash};
#[cfg(feature = "agents")]
use poorgit_hosting::pull_request::place_name;
use poorgit_hosting::pull_request::{
    DiffLine, Place, ReviewChange, ReviewRequest, Reviewable, Thread, Threads, Verdict, ViewedState,
};

#[cfg(feature = "agents")]
use crate::DiffSelection;
use crate::reviews::{Commits, place_of, rows_of};
use crate::{Command, DiffRange, ShownDiff, Source};

/// Some changes of a pull request, to choose from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Changes<'a> {
    All,
    /// Those since the user's last review, whose head this was.
    SinceReview(&'a str),
    /// Those of the last `count` commits, from `first` on, which come after `since`.
    LastCommits {
        count: u32,
        first: &'a Commit,
        since: &'a str,
    },
}

impl Changes<'_> {
    /// What to give `Review::show_since` for them.
    pub fn since(&self) -> Option<String> {
        match *self {
            Changes::All => None,
            Changes::SinceReview(since) | Changes::LastCommits { since, .. } => Some(since.into()),
        }
    }
}

/// What fetching a pull request's commits finds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FetchedCommits {
    /// Where the diff of them starts.
    pub merge_base: String,
    /// All of them since then, the newest first.
    pub history: Vec<Commit>,
}

/// The changes since a pull request's head was the commit `head`.
#[derive(Debug)]
struct Since {
    head: String,
    start: Start,
}

/// Where the diff of some changes starts.
#[derive(Debug)]
enum Start {
    Unknown,
    Finding,
    Found(String),
}

/// What fetching a pull request's commits has produced.
#[derive(Debug)]
enum FetchedState {
    Pending,
    Ready(FetchedCommits),
    Failed(String),
}

/// The conflicting files of the pull request's latest tips.
#[derive(Debug)]
enum ConflictsState {
    None,
    /// Asked for `tips` and still loading, or the lookup failed.
    Pending(Commits),
    Ready {
        tips: Commits,
        files: BTreeSet<BString>,
    },
}

/// Whether the pull request's viewed-file marks need to be loaded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ViewedLoad {
    Idle,
    Wanted,
    Loading,
    /// A load is in flight, and its answer may be stale so another must follow.
    LoadingStale,
}

impl ViewedLoad {
    fn want(&mut self) {
        *self = match *self {
            Self::Idle | Self::Wanted => Self::Wanted,
            Self::Loading | Self::LoadingStale => Self::LoadingStale,
        };
    }

    fn want_if_loading(&mut self) {
        if *self == Self::Loading {
            *self = Self::LoadingStale;
        }
    }
}

/// A pull request being reviewed: what is known of it, and what may be asked for next.
#[derive(Debug)]
pub struct Review {
    pub pull_request: Reviewable,
    pub commits: Commits,
    /// What fetching `commits` found, once that is done, or why it failed.
    fetched: FetchedState,
    /// The changes to show, or none to show all of them.
    since: Option<Since>,
    /// The `tips` whose conflicts were asked for last, and the files with them once found.
    conflicts: ConflictsState,
    pub threads: Option<Threads>,
    viewed: Option<BTreeMap<String, ViewedState>>,
    /// How many marks are being sent. What is loaded meanwhile may lack them.
    marking: usize,
    viewed_load: ViewedLoad,
    /// What the files listed change between, which `range` moves on from before its own are.
    pub listed: Option<DiffRange>,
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
            fetched: FetchedState::Pending,
            since: None,
            conflicts: ConflictsState::None,
            threads: None,
            viewed: None,
            marking: 0,
            viewed_load: ViewedLoad::Wanted,
            listed: None,
        }
    }

    /// Takes the same pull request as it is now, keeping what is known until it is loaded again.
    /// New commits take marks off the files they change.
    pub fn reopen(&mut self, pull_request: Reviewable, remote: String) {
        let now = Self::new(pull_request, remote);
        if now.commits.head != self.commits.head {
            self.viewed_load.want();
        }
        self.pull_request = now.pull_request;
        if now.commits != self.commits {
            self.fetched = FetchedState::Pending;
            let since = self.since.take();
            self.show_since(since.map(|since| since.head));
        }
        self.commits = now.commits;
    }

    /// Takes what fetching `commits` found, unless others are wanted by now, and says whether it
    /// did.
    pub fn fetched(&mut self, commits: &Commits, fetched: &Result<FetchedCommits, String>) -> bool {
        let is_wanted = self.commits == *commits;
        if is_wanted {
            self.fetched = match fetched {
                Ok(fetched) => FetchedState::Ready(fetched.clone()),
                Err(error) => FetchedState::Failed(error.clone()),
            };
        }
        is_wanted
    }

    /// The pull request's commits, the newest first, or none until they are fetched.
    pub fn history(&self) -> &[Commit] {
        match &self.fetched {
            FetchedState::Ready(fetched) => &fetched.history,
            FetchedState::Pending | FetchedState::Failed(_) => &[],
        }
    }

    /// Those of the commits whose changes are shown: all of them if the one that the changes are
    /// since is no longer among them, as after a rebase.
    pub fn history_shown(&self) -> &[Commit] {
        let history = self.history();
        let since = self.since.as_ref();
        since
            .and_then(|since| history.iter().position(|it| it.hash == since.head))
            .and_then(|end| history.get(..end))
            .unwrap_or(history)
    }

    /// Whether to fetch the commits, as where the diff starts isn't known, nor why it can't be.
    pub fn wants_commits(&self) -> bool {
        matches!(self.fetched, FetchedState::Pending)
    }

    /// Asks for the commits, and with them the tip that finding the conflicts would need.
    pub fn fetch_commits(&self) -> Command {
        let pull_request = &self.pull_request;
        Command::Review(crate::ReviewCommand::FetchReviewCommits {
            commits: self.commits.clone(),
            base_tip: (pull_request.conflicts == Some(true)).then(|| pull_request.base_tip.clone()),
        })
    }

    /// Why where the diff starts can't be found.
    pub fn merge_base_error(&self) -> Option<&str> {
        match &self.fetched {
            FetchedState::Failed(error) => Some(error.as_str()),
            FetchedState::Pending | FetchedState::Ready(_) => None,
        }
    }

    /// Has the commits fetched again, and the conflicts found, if that failed.
    pub fn retry_commits(&mut self) {
        if matches!(self.conflicts, ConflictsState::Pending(_)) {
            self.conflicts = ConflictsState::None;
        }
        if matches!(self.fetched, FetchedState::Failed(_)) {
            self.fetched = FetchedState::Pending;
        }
    }

    fn merge_base(&self) -> Option<&String> {
        match &self.fetched {
            FetchedState::Ready(fetched) => Some(&fetched.merge_base),
            FetchedState::Pending | FetchedState::Failed(_) => None,
        }
    }

    /// Which changes there are to choose from. All the commits are only offered as all changes.
    pub fn changes_to_show(&self) -> Vec<Changes<'_>> {
        let reviewed = self.pull_request.reviewed.as_deref();
        let since_review = reviewed.filter(|head| *head != self.pull_request.head);
        let history = self.history();
        let last_commits = (1..).zip(history.iter().zip(history.iter().skip(1)));
        [Changes::All]
            .into_iter()
            .chain(since_review.map(Changes::SinceReview))
            .chain(
                last_commits.map(|(count, (first, before))| Changes::LastCommits {
                    count,
                    first,
                    since: &before.hash,
                }),
            )
            .collect()
    }

    /// Shows only the changes since the pull request's head was the commit `since`, once
    /// `find_start` has found where they start, or all of them.
    pub fn show_since(&mut self, since: Option<String>) {
        self.since = since.map(|head| Since {
            head,
            start: Start::Unknown,
        });
    }

    /// The commit that `show_since` was given.
    pub fn since(&self) -> Option<&str> {
        self.since.as_ref().map(|since| since.head.as_str())
    }

    /// Asks where the changes shown start, once the commits are fetched, if that is to be found.
    pub fn find_start(&mut self) -> Option<Command> {
        let merge_base = self.merge_base()?.clone();
        let since = (self.since.as_mut()).filter(|it| matches!(it.start, Start::Unknown))?;
        since.start = Start::Finding;
        let since = since.head.clone();
        Some(Command::Review(crate::ReviewCommand::FindReviewStart {
            id: self.pull_request.id.clone(),
            commits: self.commits.clone(),
            merge_base,
            since,
        }))
    }

    /// Takes where the changes `since` start, unless others are wanted by now. All of them are
    /// shown if that can't be found, and the error is given.
    pub fn start_found(
        &mut self,
        commits: &Commits,
        since: &str,
        start: Result<String, String>,
    ) -> Result<(), String> {
        let wanted = self.since.as_mut().filter(|it| it.head == since);
        let Some(wanted) = wanted.filter(|_| self.commits == *commits) else {
            return Ok(());
        };
        match start {
            Ok(start) => {
                wanted.start = Start::Found(start);
                Ok(())
            }
            Err(error) => {
                self.show_since(None);
                Err(error)
            }
        }
    }

    /// Whether the changes shown are still to be fetched or found.
    pub fn awaits_changes(&self) -> bool {
        self.start().is_none() && self.merge_base_error().is_none()
    }

    /// Which changes are shown, to follow the pull request's name, or nothing for all of them.
    pub fn since_label(&self) -> String {
        match &self.since {
            None => String::new(),
            Some(since) => format!(" since {}", short_hash(&since.head)),
        }
    }

    /// Where the changes shown start, once that is known.
    fn start(&self) -> Option<&String> {
        match &self.since {
            None => self.merge_base(),
            Some(Since {
                start: Start::Found(start),
                ..
            }) => Some(start),
            Some(_) => None,
        }
    }

    /// What merging it now would merge. `commits` may start from an older one than the branch it
    /// goes into is at, whose merge can lack the conflicts.
    fn tips(&self) -> Commits {
        Commits {
            base: self.pull_request.base_tip.clone(),
            ..self.commits.clone()
        }
    }

    /// Asks which files conflict, once the commits are fetched, if its hosting service says that
    /// some do, unless that has been asked of the same commits.
    pub fn load_conflicts(&mut self) -> Option<Command> {
        self.merge_base()?;
        let tips = self.tips();
        let is_asked = match &self.conflicts {
            ConflictsState::Pending(asked) | ConflictsState::Ready { tips: asked, .. } => {
                *asked == tips
            }
            ConflictsState::None => false,
        };
        if self.pull_request.conflicts != Some(true) || is_asked {
            return None;
        }
        self.conflicts = ConflictsState::Pending(tips.clone());
        Some(Command::Review(crate::ReviewCommand::LoadReviewConflicts(
            tips,
        )))
    }

    /// Takes the files that conflict in merging `tips`, or none if they couldn't be found, unless
    /// others are wanted by now, and says whether it did.
    pub fn conflicts_loaded(&mut self, tips: &Commits, files: Option<BTreeSet<BString>>) -> bool {
        let is_wanted = self.tips() == *tips;
        if is_wanted {
            self.conflicts = match files {
                Some(files) => ConflictsState::Ready {
                    tips: tips.clone(),
                    files,
                },
                None => ConflictsState::Pending(tips.clone()),
            };
        }
        is_wanted
    }

    /// The files that conflict, once they are found.
    pub fn conflicting_files(&self) -> Option<&BTreeSet<BString>> {
        match &self.conflicts {
            ConflictsState::Ready { tips, files }
                if self.pull_request.conflicts == Some(true) && *tips == self.tips() =>
            {
                Some(files)
            }
            _ => None,
        }
    }

    /// The diff of the changes shown, once where they start is known.
    pub fn source(&self) -> Option<Source> {
        Some(Source::CommitRange {
            first: self.commits.base.clone(),
            parent: Some(self.start()?.clone()),
            last: self.commits.head.clone(),
        })
    }

    /// The commits that the changes shown are between, once they are known.
    pub fn range(&self) -> Option<DiffRange> {
        self.source()?.range()
    }

    /// Lists the files that the changes shown are to, once where those start is known.
    pub fn load_files(&self) -> Option<Command> {
        Some(Command::Review(crate::ReviewCommand::LoadReviewFiles {
            range: self.range()?,
        }))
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

    /// Whether toggling `files` marks them as viewed, or as not, since they all are.
    pub fn toggles_to_viewed(&self, files: &[&File]) -> bool {
        self.viewed(files.iter().copied()) != Some(ViewedState::Viewed)
    }

    /// Marks `files` at once, and gives the command that marks them on the hosting service, which
    /// marks them as they are at the head: the user must have been shown those.
    pub fn mark<'a>(
        &mut self,
        files: impl IntoIterator<Item = &'a File>,
        is_viewed: bool,
    ) -> Result<Command, String> {
        if self.listed.is_none() || self.listed != self.range() {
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
        self.viewed_load.want_if_loading();
        Ok(Command::Review(crate::ReviewCommand::MarkViewed {
            pull_request: Box::new(self.pull_request.clone()),
            paths,
            viewed: is_viewed,
        }))
    }

    /// Whether marks are yet to be made on the hosting service.
    pub fn is_marking(&self) -> bool {
        self.marking > 0
    }

    /// Takes that as many marks as `marks` were sent, or couldn't be, so that what is so has to be
    /// loaded.
    pub fn marked(&mut self, marks: usize, succeeded: bool) -> Option<Command> {
        self.marking = self.marking.saturating_sub(marks);
        if !succeeded {
            self.viewed_load.want();
        }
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
        self.viewed_load.want();
    }

    pub fn load_viewed_if_wanted(&mut self) -> Option<Command> {
        if self.viewed_load != ViewedLoad::Wanted || self.is_marking() {
            return None;
        }
        self.viewed_load = ViewedLoad::Loading;
        Some(Command::Review(crate::ReviewCommand::LoadViewedFiles(
            Box::new(self.pull_request.clone()),
        )))
    }

    /// Takes which files are viewed, or asks again if they may lack a mark made since. The last
    /// ones stay if they couldn't be loaded.
    pub fn viewed_loaded(
        &mut self,
        viewed: Option<BTreeMap<String, ViewedState>>,
    ) -> Option<Command> {
        let was_stale = self.viewed_load == ViewedLoad::LoadingStale;
        self.viewed_load = if was_stale {
            ViewedLoad::Wanted
        } else {
            ViewedLoad::Idle
        };
        if !was_stale && viewed.is_some() {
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
        if !self.is_diff(&shown.request.source) {
            return Vec::new();
        }
        let threads = self.threads_on(&shown.request.source).into_iter();
        threads
            .filter_map(|thread| {
                let rows = rows_of(thread, shown.lines())?;
                Some((thread.id.as_str(), rows))
            })
            .collect()
    }

    /// The threads on the diff `source`, if those known are of the same commit. One on deleted
    /// lines is only on the whole diff, as the old lines of another are numbered otherwise.
    pub fn threads_on(&self, source: &Source) -> Vec<&Thread> {
        let threads = self.threads.as_ref();
        let threads = threads.filter(|threads| threads.head == self.pull_request.head);
        let threads = threads.into_iter().flat_map(|threads| &threads.threads);
        threads
            .filter(|thread| self.numbers_lines_of(source, &thread.place))
            .collect()
    }

    /// Whether the line numbers of `place` are those of the diff `source` of this pull request.
    pub fn numbers_lines_of(&self, source: &Source, place: &Place) -> bool {
        // Of all that it changes, or of all that it changes in some files.
        let is_whole = matches!(
            source,
            Source::CommitRange { parent, .. } if parent.as_ref() == self.merge_base()
        );
        is_whole || !is_on_old_lines(place)
    }

    /// Where a comment on the rows of the diff `source` that show `lines` goes, as
    /// `reviews::place_of` has it, or why it can't go there.
    pub fn place_of(
        &self,
        source: &Source,
        lines: &[&Shown],
        of_blocks: bool,
    ) -> Result<Place, &'static str> {
        let place = place_of(lines, of_blocks)?;
        if !self.numbers_lines_of(source, &place) {
            return Err("Show all changes to comment on deleted lines");
        }
        Ok(place)
    }

    /// Whether `source` is the diff of this pull request, or of some of its files.
    pub fn is_diff(&self, source: &Source) -> bool {
        matches!(source, Source::CommitRange { last, .. } if *last == self.pull_request.head)
    }

    /// What a comment for an agent on `lines` of `source` is on, if that is the diff of this pull
    /// request.
    #[cfg(feature = "agents")]
    pub fn comment_on(&self, source: &Source, lines: Vec<FileLines>) -> Option<DiffSelection> {
        let (base, last) = source.range().filter(|_| self.is_diff(source))?;
        Some(DiffSelection::Range {
            name: Some(self.name()),
            base,
            last,
            files: lines,
        })
    }

    /// The lines of `shown` that thread `id` is on, and its comments for an agent to address, after
    /// the user's own `text`. One whose lines have changed, or aren't in the diff or read yet, stands
    /// for its file.
    #[cfg(feature = "agents")]
    pub fn thread_for_agent(
        &self,
        id: &str,
        shown: &ShownDiff,
        text: &str,
    ) -> Result<(Vec<FileLines>, String), String> {
        if !self.is_diff(&shown.request.source) {
            return Err("The diff shown isn't the pull request's".into());
        }
        let thread = self.thread(id)?;
        let lines = Some(thread)
            .filter(|thread| self.numbers_lines_of(&shown.request.source, &thread.place))
            .and_then(|thread| shown.lines().get(rows_of(thread, shown.lines())?));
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
        Command::Review(crate::ReviewCommand::Submit(Box::new(ReviewRequest {
            pull_request: self.pull_request.clone(),
            change,
        })))
    }

    /// Comments on `rows` of `shown` in the pending review.
    pub fn comment(
        &self,
        shown: &ShownDiff,
        rows: RangeInclusive<usize>,
        body: String,
    ) -> Result<Command, String> {
        if !self.is_diff(&shown.request.source) {
            return Err("The diff shown isn't the pull request's".into());
        }
        let place = self.place_of(&shown.request.source, &shown.lines_of(rows), false)?;
        Ok(self.change(ReviewChange::Comment { place, body }))
    }

    pub fn reply(&self, thread: String, body: String) -> Command {
        self.change(ReviewChange::Reply { thread, body })
    }

    pub fn submit(&self, verdict: Verdict, summary: String) -> Command {
        self.change(ReviewChange::Submit { verdict, summary })
    }
}

fn is_on_old_lines(place: &Place) -> bool {
    matches!(
        place.lines,
        Some((DiffLine::Old(_), _) | (_, DiffLine::Old(_)))
    )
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
    use poorgit_git::test_support::blank_commit;
    use poorgit_hosting::pull_request::{self, Comment, PullRequest, State};
    use poorgit_hosting::{HostedRepo, Provider};
    use poorgit_renderer::Update;
    use pretty_assertions::assert_eq;

    use super::*;
    use crate::{DiffRequest, DiffSettings};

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
            stamp: None,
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
            settings: DiffSettings::default(),
            in_order: false,
            generated: crate::GeneratedFiles::Show,
            version: None,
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
        let source = Source::CommitRange {
            first: "base".into(),
            parent: Some("start".into()),
            last: "head".into(),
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
            base_tip: "tip".into(),
            conflicts: Some(false),
            auto_merge: false,
            head: "head".into(),
            pending: 0,
            reviewed: None,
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

    fn from_start(history: Vec<Commit>) -> Result<FetchedCommits, String> {
        Ok(FetchedCommits {
            merge_base: "start".into(),
            history,
        })
    }

    fn fetch(review: &mut Review) {
        review.fetched(&review.commits.clone(), &from_start(Vec::new()));
    }

    #[test]
    fn finds_the_files_that_conflict_until_either_branch_moves() {
        let mut review = review();
        assert_eq!(review.load_conflicts(), None, "it has none");
        let conflicting = Reviewable {
            conflicts: Some(true),
            ..review.pull_request.clone()
        };
        review.reopen(conflicting.clone(), "origin".into());
        let tips = Commits {
            remote: "origin".into(),
            base: "tip".into(),
            head: "head".into(),
        };
        let load = Some(Command::Review(crate::ReviewCommand::LoadReviewConflicts(
            tips.clone(),
        )));
        assert_eq!(review.load_conflicts(), None, "its commits come first");
        fetch(&mut review);
        assert_eq!(review.load_conflicts(), load);
        assert_eq!(review.load_conflicts(), None, "asked already");
        review.conflicts_loaded(&tips, None);
        assert_eq!(review.load_conflicts(), None, "until it is retried");
        review.retry_commits();
        assert_eq!(review.load_conflicts(), load);
        let files = BTreeSet::from(["a.rs".into()]);
        review.conflicts_loaded(&tips, Some(files.clone()));
        review.retry_commits();
        assert_eq!(review.conflicting_files(), Some(&files));

        let moved = Reviewable {
            base_tip: "newer".into(),
            ..conflicting.clone()
        };
        review.reopen(moved, "origin".into());
        assert_eq!(review.conflicting_files(), None);
        assert!(review.load_conflicts().is_some());
        review.conflicts_loaded(&tips, Some(files));
        assert_eq!(review.conflicting_files(), None, "of the older tip");
    }

    #[test]
    fn knows_where_its_diff_starts_until_its_commits_change() {
        let mut review = review();
        let commits = review.commits.clone();
        let others = Commits {
            head: "older".into(),
            ..commits.clone()
        };
        assert!(!review.fetched(&others, &from_start(Vec::new())));
        assert!(review.wants_commits());
        assert!(review.fetched(&commits, &Err("offline".into())));
        assert_eq!(review.merge_base_error(), Some("offline"));
        assert!(!review.wants_commits(), "until it is retried");
        review.retry_commits();
        assert!(review.wants_commits());
        assert_eq!(review.load_files(), None);

        review.fetched(&commits, &from_start(Vec::new()));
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
    fn offers_the_changes_since_the_last_review_and_of_the_last_commits() {
        let mut review = review();
        let history = ["head", "second", "first"]
            .map(|hash| blank_commit(hash, &[]))
            .to_vec();
        review.fetched(&review.commits.clone(), &from_start(history.clone()));
        let last = |count: u32, first: usize| Changes::LastCommits {
            count,
            first: &history[first],
            since: &history[first + 1].hash,
        };
        assert_eq!(
            review.changes_to_show(),
            [Changes::All, last(1, 0), last(2, 1)]
        );
        for (reviewed, is_offered) in [("head", false), ("second", true)] {
            review.pull_request.reviewed = Some(reviewed.into());
            let offered = review.changes_to_show();
            assert_eq!(
                offered.contains(&Changes::SinceReview(reviewed)),
                is_offered,
                "{reviewed}"
            );
        }
    }

    #[test]
    fn shows_the_changes_since_a_commit_once_it_knows_where_they_start() -> Result<(), String> {
        let mut review = review();
        let commits = review.commits.clone();
        let since = "0123456789";
        review.show_since(Some(since.into()));
        assert_eq!(review.since_label(), " since 01234567");
        assert_eq!(review.find_start(), None, "its commits come first");
        fetch(&mut review);
        let find = Command::Review(crate::ReviewCommand::FindReviewStart {
            id: review.pull_request.id.clone(),
            commits: commits.clone(),
            merge_base: "start".into(),
            since: since.into(),
        });
        assert_eq!(review.find_start(), Some(find));
        assert_eq!(review.find_start(), None, "asked already");
        assert!(review.awaits_changes());
        assert_eq!(review.range(), None, "rather than all of them");

        review.start_found(&commits, "other", Ok("other".into()))?;
        assert_eq!(review.range(), None, "of changes no longer wanted");
        review.start_found(&commits, since, Ok("seen".into()))?;
        assert_eq!(review.range(), Some((Some("seen".into()), "head".into())));
        assert_eq!(review.find_start(), None);

        let pushed = Reviewable {
            head: "newer".into(),
            ..review.pull_request.clone()
        };
        review.reopen(pushed, "origin".into());
        assert_eq!(review.since_label(), " since 01234567");
        review.start_found(&commits, since, Ok("seen".into()))?;
        assert_eq!(review.range(), None, "of the older head");
        fetch(&mut review);
        assert!(review.find_start().is_some());
        let commits = review.commits.clone();
        let failed = review.start_found(&commits, since, Err("offline".into()));
        assert_eq!(failed, Err("offline".into()));
        let all = Some((Some("start".into()), "newer".into()));
        assert_eq!((review.since_label().as_str(), review.range()), ("", all));
        Ok(())
    }

    /// The diff of only some of the pull request's changes.
    fn partial_rendering() -> ShownDiff {
        let source = Source::CommitRange {
            first: "base".into(),
            parent: Some("seen".into()),
            last: "head".into(),
        };
        rendering(source, None)
    }

    #[cfg(feature = "agents")]
    #[test]
    fn gives_an_agent_no_other_lines_for_a_thread_on_deleted_ones() -> Result<(), String> {
        let mut review = review();
        fetch(&mut review);
        let on = |id: &str, shown: &ShownDiff| {
            let (lines, _) = review.thread_for_agent(id, shown, "Fix")?;
            let lines = lines.iter().map(FileLines::describe);
            Ok::<_, String>(lines.collect::<Vec<_>>())
        };
        let on_lines = on("deleted", &review_rendering())?;
        assert_ne!(on_lines, [""]);
        assert_eq!(on("deleted", &partial_rendering())?, [""], "its file");
        assert_eq!(on("added", &partial_rendering())?, ["line 2"]);
        Ok(())
    }

    #[test]
    fn keeps_deleted_lines_out_of_comments_on_only_some_changes() -> Result<(), String> {
        let mut review = review();
        fetch(&mut review);
        let some = partial_rendering();
        let threads = review.thread_rows(&some).into_iter();
        assert_eq!(threads.map(|(id, _)| id).collect::<Vec<_>>(), ["added"]);
        let refused = Err("Show all changes to comment on deleted lines".into());
        assert_eq!(review.comment(&some, 6..=6, "Why?".into()), refused);
        assert_eq!(review.comment(&some, 6..=7, "Why?".into()), refused);
        review.comment(&some, 7..=7, "Why?".into())?;
        review.comment(&review_rendering(), 6..=6, "Why?".into())?;
        Ok(())
    }

    #[test]
    fn places_threads_only_on_their_pull_requests_diff() {
        let mut review = review();
        fetch(&mut review);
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
        let mut review = review();
        fetch(&mut review);
        let command = review.comment(&review_rendering(), 6..=7, "Why?".into())?;
        let Command::Review(crate::ReviewCommand::Submit(request)) = command else {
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
        fetch(&mut review);
        review.listed = review.range();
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
            review.marked(1, true),
            Some(Command::Review(crate::ReviewCommand::LoadViewedFiles(_)))
        ));

        review.viewed_loaded(Some(unviewed()));
        review.mark(&files, true)?;
        review.mark(&files, false)?;
        assert!(review.load_viewed().is_none(), "marks are on their way");
        assert!(review.marked(1, true).is_none(), "one still is");
        assert!(review.is_marking());
        review.mark(&files, true)?;
        assert!(matches!(
            review.marked(2, true),
            Some(Command::Review(crate::ReviewCommand::LoadViewedFiles(_)))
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
        fetch(&mut review);
        review.listed = review.range();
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

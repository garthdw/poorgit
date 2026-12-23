//! Reviewing one pull request: what its files, threads and marks are as they load, and what
//! sending a comment or a mark asks of the session.

use std::collections::BTreeMap;
use std::ops::{Range, RangeInclusive};

#[cfg(feature = "agents")]
use poorgit_diff::FileLines;
use poorgit_git::File;
use poorgit_git::bstr::ByteSlice;
#[cfg(feature = "agents")]
use poorgit_hosting::pull_request::Thread;
use poorgit_hosting::pull_request::{
    ReviewChange, ReviewRequest, Reviewable, Threads, Verdict, ViewedState,
};

#[cfg(feature = "agents")]
use crate::reviews::place_name;
use crate::reviews::{Commits, place_of, rows_of};
use crate::{Command, ShownDiff};

/// A pull request being reviewed: what is known of it, and what may be asked for next.
#[derive(Debug)]
pub struct Review {
    pub pull_request: Reviewable,
    pub commits: Commits,
    pub threads: Option<Threads>,
    viewed: Option<BTreeMap<String, ViewedState>>,
    /// How many marks are being sent.
    marking: usize,
    /// How many marks were ever made, and how many had been as `viewed` was last asked for: one
    /// made since may be missing from the answer.
    marks: u64,
    marks_as_asked: u64,
    wants_viewed: bool,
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
            threads: None,
            viewed: None,
            marking: 0,
            marks: 0,
            marks_as_asked: 0,
            wants_viewed: false,
            listed: None,
        }
    }

    /// Takes the same pull request as it is now, keeping what is known until it is loaded again.
    pub fn reopen(&mut self, pull_request: Reviewable, remote: String) {
        let now = Self::new(pull_request, remote);
        self.pull_request = now.pull_request;
        self.commits = now.commits;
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
            return Err("There are no files to mark here".into());
        }
        viewed.extend(paths.iter().map(|path| (path.clone(), state)));
        self.marking += 1;
        self.marks += 1;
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
        self.wants_viewed = true;
        self.load_viewed_if_wanted()
    }

    fn load_viewed_if_wanted(&mut self) -> Option<Command> {
        if !self.wants_viewed || self.marking > 0 {
            return None;
        }
        self.wants_viewed = false;
        self.marks_as_asked = self.marks;
        Some(Command::LoadViewedFiles(Box::new(
            self.pull_request.clone(),
        )))
    }

    /// Takes which files are viewed, or asks again if they may lack a mark made since.
    pub fn viewed_loaded(&mut self, viewed: BTreeMap<String, ViewedState>) -> Option<Command> {
        if self.marks == self.marks_as_asked {
            self.viewed = Some(viewed);
        } else {
            self.wants_viewed = true;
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
        let Some(threads) = self.threads.as_ref().filter(|_| self.is_shown(shown)) else {
            return Vec::new();
        };
        if threads.head != self.pull_request.head {
            return Vec::new();
        }
        let threads = threads.threads.iter();
        threads
            .filter_map(|thread| {
                let rows = rows_of(thread, shown.lines())?;
                Some((thread.id.as_str(), rows))
            })
            .collect()
    }

    /// Whether `shown` is the diff of this pull request, or of some of its files, rather than of
    /// its last commit.
    fn is_shown(&self, shown: &ShownDiff) -> bool {
        shown.name.is_some()
            && shown
                .commits()
                .is_some_and(|(hash, _)| hash == self.pull_request.head)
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

    use poorgit_git::DiffSide;
    use poorgit_git::bstr::BString;
    use poorgit_hosting::pull_request::{self, Comment, Place, PullRequest, State};
    use poorgit_hosting::{HostedRepo, Provider};
    use poorgit_renderer::Update;
    use pretty_assertions::assert_eq;

    use super::*;
    use crate::{DiffRequest, Source};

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
    fn places_threads_only_on_their_pull_requests_diff() {
        let review = review();
        assert_eq!(
            review.thread_rows(&review_rendering()),
            [("deleted", 6..7), ("added", 7..8)]
        );
        let unstaged = rendering(Source::Side(DiffSide::Unstaged), None);
        assert_eq!(review.thread_rows(&unstaged), []);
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
        assert!(review.viewed_loaded(unviewed()).is_none());
        review.load_viewed();
        review.mark(&files, true)?;
        assert_eq!(review.viewed(&files), Some(ViewedState::Viewed));
        assert!(review.viewed_loaded(unviewed()).is_none());
        assert_eq!(review.viewed(&files), Some(ViewedState::Viewed));
        assert!(matches!(
            review.marked(true),
            Some(Command::LoadViewedFiles(_))
        ));

        review.viewed_loaded(unviewed());
        review.mark(&files, true)?;
        assert!(review.load_viewed().is_none(), "a mark is on its way");
        assert!(matches!(
            review.marked(true),
            Some(Command::LoadViewedFiles(_))
        ));
        Ok(())
    }

    #[test]
    fn marks_no_file_viewed_at_a_head_whose_files_arent_listed() -> Result<(), String> {
        let files = [file("a.rs")];
        let mut review = review();
        review.listed = Some(review.commits.clone());
        review.load_viewed();
        let unviewed = BTreeMap::from([("a.rs".to_owned(), ViewedState::Unviewed)]);
        review.viewed_loaded(unviewed);
        let newer = Reviewable {
            head: "newer".into(),
            ..review.pull_request.clone()
        };
        review.reopen(newer, "origin".into());
        assert!(review.mark(&files, true).is_err());
        Ok(())
    }
}

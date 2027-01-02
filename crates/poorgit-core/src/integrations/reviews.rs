//! Reading and writing reviews of open pull requests on their forge, and mapping their
//! comments to and from diff rows.

use std::collections::BTreeMap;
use std::ops::{Range, RangeInclusive};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anyhow::{Context as _, Result, bail, ensure};
use poorgit_diff::{DiffLine as Shown, Kind};
use poorgit_git::Repo;
use poorgit_git::command_log::CommandLog;
use poorgit_hosting::HostedRepo;
use poorgit_hosting::forge::{Fetched, Forges, HostedRemote};
use poorgit_hosting::pull_request::{
    BuildsOn, Cache, DiffLine, MergeOffer, Place, ReviewRequest, Reviewable, StackLink, State,
    Thread, ThreadState, Threads, ViewedState, in_stacks, stack_link,
};
use serde::{Deserialize, Serialize};
use tempfile::TempDir;

use crate::lock;
use crate::pull_requests::{hosted_remotes, log_cache_error, pull_request_line};

/// The open pull requests, and the remote they go into.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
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

/// How long the hosting service is given to work out what the list of pull requests lacks before it
/// is asked again.
pub const TIME_TO_RECHECK: Duration = Duration::from_secs(3);

/// Has the list of pull requests loaded again by itself, for what the hosting service is still
/// working out.
#[derive(Debug, Default)]
pub struct Rechecks {
    /// How many more times to.
    left: u8,
    /// The number of each pull request that went into the branch of one merged since, and that
    /// branch, until the hosting service has it go into another.
    retargeting: Vec<(u64, String)>,
}

impl Rechecks {
    /// Allows a few, as the user asked for the list.
    pub fn renew(&mut self) {
        self.left = 3;
    }

    /// Waits for those `listed` that go into the branches of the pull requests `merged` with
    /// `pull_request` to go into another, which the hosting service sees to after the merge.
    pub fn await_retargeting(
        &mut self,
        listed: &[Reviewable],
        pull_request: &Reviewable,
        merged: &[u64],
    ) {
        let is_next_in_stack = |it: &Reviewable| {
            (pull_request.stack.as_ref().zip(it.stack.as_ref()))
                .is_some_and(|(own, on)| on.number == own.number && on.position == own.position + 1)
        };
        let waiting = listed.iter().filter(|it| {
            it.based_on.is_some_and(|number| merged.contains(&number)) || is_next_in_stack(it)
        });
        let waiting = waiting.map(|it| (it.summary.number, it.base_ref_name.clone()));
        self.retargeting.extend(waiting);
    }

    /// Whether to load the list again after `TIME_TO_RECHECK`, as the hosting service has yet to
    /// say which of the pull requests `listed` conflict, or to have one go into another branch than
    /// that of a merged one. That is done a few times at most, in case it never does, as where the
    /// merged branch is kept.
    pub fn start(&mut self, listed: &[Reviewable]) -> bool {
        self.retargeting.retain(|(number, base)| {
            (listed.iter()).any(|it| it.summary.number == *number && it.base_ref_name == *base)
        });
        if self.left == 0 {
            self.retargeting.clear();
            return false;
        }
        let waits = !self.retargeting.is_empty() || listed.iter().any(|it| it.conflicts.is_none());
        if waits {
            self.left -= 1;
        }
        waits
    }
}

/// Reads and writes the reviews of the pull requests on the forges enabled.
pub(crate) struct Reviews {
    forges: Forges,
    /// The hosting service of each domain that its name doesn't tell.
    services: BTreeMap<String, String>,
    cache: Option<Cache<Loaded>>,
    log: CommandLog,
    /// Whether the pull requests have been asked for, after which those cached are older than
    /// what the frontend has.
    has_loaded: AtomicBool,
    /// Held while a comment, review or mark is sent: GitHub allows one pending review, which two
    /// comments sent at once would both try to start.
    sending: Mutex<()>,
    /// Holds the videos downloaded, once one has been, and is deleted with the session.
    videos: Mutex<Option<TempDir>>,
}

impl Reviews {
    pub(crate) fn new(
        forges: Forges,
        services: BTreeMap<String, String>,
        cache: Option<Cache<Loaded>>,
        log: CommandLog,
    ) -> Self {
        Self {
            forges,
            services,
            cache,
            log,
            has_loaded: AtomicBool::new(false),
            sending: Mutex::new(()),
            videos: Mutex::new(None),
        }
    }

    /// Lists the open pull requests into the base remote's repository. The remotes are read from
    /// `head_repo`, which isn't held across commands. The first time, `show` is given those that an
    /// earlier run cached for `workdir`, if any, before their forge is asked.
    pub(crate) fn load(
        &self,
        repo: &Mutex<Repo>,
        head_repo: &Mutex<Repo>,
        workdir: &Path,
        show: impl FnOnce(Loaded),
    ) -> Result<Fetched<Loaded>> {
        let remotes = hosted_remotes(&mut lock(head_repo), &self.forges, &self.services)?;
        self.forges.fetch_from_base(
            remotes,
            |key| lock(repo).remotes().with_setting(key),
            |forge, base| {
                if !self.has_loaded.swap(true, Ordering::Relaxed)
                    && let Some(cached) = self.cached(workdir, base)
                {
                    show(cached);
                }
                let loaded = Loaded {
                    remote: base.name.clone(),
                    pull_requests: in_stacks(forge.reviewable(&base.repo)?),
                };
                if let Some(cache) = &self.cache {
                    log_cache_error(&self.log, cache.save(workdir, loaded.clone()));
                }
                Ok(loaded)
            },
        )
    }

    /// The remotes that pull requests can go into, read from `head_repo` as `load` does.
    pub(crate) fn base_remotes(&self, head_repo: &Mutex<Repo>) -> Result<Vec<HostedRemote>> {
        let remotes = hosted_remotes(&mut lock(head_repo), &self.forges, &self.services)?;
        let remotes = self.forges.signed_in(remotes)?;
        ensure!(!remotes.is_empty(), self.forges.no_remotes());
        Ok(remotes)
    }

    /// The pull requests cached for `workdir`, unless they go into another repository than `base`,
    /// as after the user chose another base remote or changed its URL.
    fn cached(&self, workdir: &Path, base: &HostedRemote) -> Option<Loaded> {
        let cached = log_cache_error(&self.log, self.cache.as_ref()?.load(workdir))??;
        let mut pull_requests = cached.pull_requests.iter();
        let is_of_base = cached.remote == base.name && pull_requests.all(|it| it.repo == base.repo);
        is_of_base.then_some(cached)
    }

    /// Reads the threads and remarks on `pull_request`.
    pub(crate) fn threads(&self, pull_request: &Reviewable) -> Result<Threads> {
        (self.forges.for_repo(&pull_request.repo)?).threads(pull_request)
    }

    /// Deletes comment `id` of the pending review of `pull_request`.
    pub(crate) fn delete_comment(&self, pull_request: &Reviewable, id: &str) -> Result<()> {
        let _one_at_a_time = lock(&self.sending);
        (self.forges.for_repo(&pull_request.repo)?).delete_pending_comment(pull_request, id)
    }

    /// Sends `request` to its forge.
    pub(crate) fn review(&self, request: &ReviewRequest) -> Result<()> {
        let _one_at_a_time = lock(&self.sending);
        (self.forges.for_repo(&request.pull_request.repo)?).review(request)
    }

    /// What can be done about merging `pull_request`, or why it can't be merged as it is.
    pub(crate) fn merges(&self, pull_request: &Reviewable) -> Result<MergeOffer> {
        (self.forges.for_repo(&pull_request.repo)?).merges(pull_request)
    }

    /// How to put `pull_request` in a stack, as the pull requests are now, or why it can't be.
    /// `likely_below` has the ids of those that it seems to build on.
    pub(crate) fn stack_link(
        &self,
        pull_request: &Reviewable,
        mut likely_below: Vec<String>,
    ) -> Result<StackLink> {
        let forge = self.forges.for_repo(&pull_request.repo)?;
        let ask = |ids: &[String]| -> Result<BTreeMap<String, BuildsOn>> {
            let found = forge.builds_on(&pull_request.repo, ids)?.into_iter();
            Ok(found.map(|it| (it.pull_request.id.clone(), it)).collect())
        };
        let gone = |number: u64| format!("#{number} can't be found any more");
        likely_below.push(pull_request.id.clone());
        let mut known = ask(&likely_below)?;
        let number = pull_request.summary.number;
        let selected = known.get(&pull_request.id).with_context(|| gone(number))?;
        let selected = selected.pull_request.clone();
        match selected.summary.state {
            State::Open | State::Draft => {}
            State::Merged => bail!("#{number} is already merged"),
            State::Closed => bail!("#{number} is closed"),
        }
        stack_link(selected, |it| {
            let number = it.summary.number;
            if !known.contains_key(&it.id) {
                known.extend(ask(std::slice::from_ref(&it.id))?);
            }
            let found = known.remove(&it.id).with_context(|| gone(number))?;
            let base = &found.pull_request.base_ref_name;
            if let [one, other, ..] = &found.open[..] {
                bail!(
                    "#{number} goes into {base}, the branch of both #{} and #{}, so it isn't clear \
                     which one to stack it on",
                    one.summary.number,
                    other.summary.number
                );
            }
            if let (true, Some(merged)) = (found.open.is_empty(), found.merged) {
                bail!(
                    "#{number} goes into {base}, the branch of #{}, which is merged already. Change \
                     its base to {} first",
                    merged.number,
                    merged.into
                );
            }
            Ok(found.open.into_iter().next())
        })
    }

    /// Which files of `pull_request` the user has viewed, by path.
    pub(crate) fn viewed_files(
        &self,
        pull_request: &Reviewable,
    ) -> Result<BTreeMap<String, ViewedState>> {
        (self.forges.for_repo(&pull_request.repo)?).viewed_files(pull_request)
    }

    /// Marks the files of `pull_request` at `paths` as viewed, or as not `viewed`, one mark at a
    /// time, so that the last one asked for is the one that stays.
    pub(crate) fn mark_viewed(
        &self,
        pull_request: &Reviewable,
        paths: &[String],
        viewed: bool,
    ) -> Result<()> {
        let _one_at_a_time = lock(&self.sending);
        (self.forges.for_repo(&pull_request.repo)?).mark_viewed(pull_request, paths, viewed)
    }

    /// The file of the image at `url` in the text of a pull request into `repo`.
    pub(crate) fn image(&self, repo: &HostedRepo, url: &str) -> Result<Vec<u8>> {
        self.forges.for_repo(repo)?.image(repo, url)
    }

    /// Downloads the video at `url` in the text of a pull request into `repo`.
    pub(crate) fn video(&self, repo: &HostedRepo, url: &str) -> Result<PathBuf> {
        let forge = self.forges.for_repo(repo)?;
        let directory = {
            let mut videos = lock(&self.videos);
            let directory = match videos.take() {
                Some(directory) => directory,
                None => tempfile::tempdir()?,
            };
            videos.insert(directory).path().to_owned()
        };
        forge.video(repo, url, &directory)
    }
}

/// Where a comment on the rows showing `lines` goes. One on a selection `of_blocks`, of change
/// units or entities, is on their new lines, or where they only delete, their old ones: starting
/// from a deletion would take in its neighbours' changes too, as git groups the deletions first.
pub(crate) fn place_of(lines: &[&Shown], of_blocks: bool) -> Result<Place, &'static str> {
    let path = &lines.first().ok_or("Select lines to comment on")?.path;
    if lines.iter().any(|line| line.path != *path) {
        return Err("A comment can only be on one file");
    }
    let changed = if of_blocks {
        changed_lines(lines)
    } else {
        None
    };
    Ok(Place {
        path: path.clone(),
        lines: changed.or_else(|| shown_lines(lines)),
    })
}

/// The first and last new line that `lines` change, or where they only delete, old one.
fn changed_lines(lines: &[&Shown]) -> Option<(DiffLine, DiffLine)> {
    let of_side = |deleted| {
        let changes = lines.iter().flat_map(|line| line.change_lines());
        let numbers = changes
            .filter(move |change| change.deleted == deleted)
            .map(|change| change.line);
        Some((numbers.clone().min()?, numbers.max()?))
    };
    of_side(false)
        .map(|(first, last)| (DiffLine::New(first), DiffLine::New(last)))
        .or_else(|| of_side(true).map(|(first, last)| (DiffLine::Old(first), DiffLine::Old(last))))
}

/// The first and last line of the file that `lines` show.
fn shown_lines(lines: &[&Shown]) -> Option<(DiffLine, DiffLine)> {
    let ends = |line: &&Shown| match &line.kind {
        // Before the first line, for a file deleted whole.
        Kind::HunkHeader { new_line: 0 } => None,
        Kind::Span {
            new_lines: Some(new),
            ..
        } => Some((DiffLine::New(*new.start()), DiffLine::New(*new.end()))),
        Kind::Span {
            old_lines: Some(old),
            ..
        } => Some((DiffLine::Old(*old.start()), DiffLine::Old(*old.end()))),
        kind => pull_request_line(kind).map(|line| (line, line)),
    };
    let first = lines.iter().find_map(ends)?.0;
    let last = lines.iter().rev().find_map(ends)?.1;
    // A renderer may show lines out of order, and GitHub refuses a range that runs backwards.
    Some(match (first, last) {
        (DiffLine::New(one), DiffLine::New(other)) => {
            (DiffLine::New(one.min(other)), DiffLine::New(one.max(other)))
        }
        (DiffLine::Old(one), DiffLine::Old(other)) => {
            (DiffLine::Old(one.min(other)), DiffLine::Old(one.max(other)))
        }
        ends => ends,
    })
}

/// What the gutter shows beside a row with comments. One that ends on the row, which is where
/// GitHub shows it, is shown over one that goes on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Mark {
    pub is_end: bool,
    pub state: ThreadState,
}

impl Mark {
    /// The mark of `thread` beside the row showing `lines`, if it is on it.
    pub fn of(thread: &Thread, lines: &[Shown]) -> Option<Self> {
        if thread.is_outdated {
            return None;
        }
        let is_end = lines
            .iter()
            .filter(|line| line.path == thread.place.path)
            .filter_map(|line| ends_on(&thread.place, line))
            .max()?;
        Some(Self {
            is_end,
            state: thread.state(),
        })
    }
}

/// The rows from the first to the last that `thread` is on, of those showing `lines`.
pub fn rows_of(thread: &Thread, lines: &[Vec<Shown>]) -> Option<Range<usize>> {
    let is_on = |lines: &Vec<Shown>| Mark::of(thread, lines).is_some();
    let first = lines.iter().position(is_on)?;
    let last = lines.iter().rposition(is_on)?;
    Some(first..last + 1)
}

/// Whether a comment at `place` ends on `line` of its file, if it is on it.
fn ends_on(place: &Place, line: &Shown) -> Option<bool> {
    let Some((first, last)) = place.lines else {
        return (line.kind == Kind::FileHeader).then_some(true);
    };
    let (new, old) = match &line.kind {
        // An entity's header stands for all its changes, which have rows of their own.
        Kind::Span { .. }
            if line
                .entity
                .as_ref()
                .is_some_and(|entity| entity.unit.is_none()) =>
        {
            return None;
        }
        Kind::Span {
            new_lines,
            old_lines,
        } => (new_lines.clone(), old_lines.clone()),
        Kind::Added { new_line }
        | Kind::Context {
            new_line: Some(new_line),
        } => (Some(*new_line..=*new_line), None),
        Kind::Deleted { old_line, .. } => (None, Some(*old_line..=*old_line)),
        _ => return None,
    };
    let holds = |at: DiffLine| match at {
        DiffLine::New(at) => new.as_ref().is_some_and(|lines| lines.contains(&at)),
        DiffLine::Old(at) => old.as_ref().is_some_and(|lines| lines.contains(&at)),
    };
    let overlaps = |lines: &Option<RangeInclusive<u32>>, first, last| {
        lines
            .as_ref()
            .is_some_and(|lines| *lines.start() <= last && first <= *lines.end())
    };
    let is_on = match (first, last) {
        (DiffLine::New(first), DiffLine::New(last)) => overlaps(&new, first, last),
        (DiffLine::Old(first), DiffLine::Old(last)) => overlaps(&old, first, last),
        // Which lines lie between the two sides only the whole diff says.
        _ => holds(first) || holds(last),
    };
    is_on.then(|| holds(last))
}

#[cfg(test)]
mod tests {
    use super::*;
    use poorgit_hosting::pull_request::place_name;
    use pretty_assertions::assert_eq;

    fn line(path: &str, kind: Kind) -> Shown {
        Shown {
            path: path.into(),
            kind,
            entity: None,
        }
    }

    #[test]
    fn places_a_comment_on_the_selected_lines() {
        let context = |new_line| Kind::Context {
            new_line: Some(new_line),
        };
        let deleted = |new_line, old_line| Kind::Deleted { new_line, old_line };
        let added = |new_line| Kind::Added { new_line };
        let span = |new_lines, old_lines| Kind::Span {
            new_lines,
            old_lines,
        };
        for (kinds, of_lines, of_blocks) in [
            (vec![Kind::FileHeader], "a", "a"),
            (vec![Kind::HunkHeader { new_line: 0 }], "a", "a"),
            (vec![context(4)], "a R4", "a R4"),
            (vec![added(4), added(5)], "a R4-R5", "a R4-R5"),
            (vec![deleted(4, 3), deleted(4, 4)], "a L3-L4", "a L3-L4"),
            (vec![deleted(4, 3), added(4)], "a L3-R4", "a R4"),
            (
                vec![context(3), added(4), added(5), context(6)],
                "a R3-R6",
                "a R4-R5",
            ),
            (vec![added(9), added(4)], "a R4-R9", "a R4-R9"),
            (
                vec![span(Some(2..=3), None), span(Some(7..=9), Some(5..=6))],
                "a R2-R9",
                "a R2-R9",
            ),
            (vec![span(None, Some(5..=6))], "a L5-L6", "a L5-L6"),
        ] {
            let lines: Vec<_> = kinds.into_iter().map(|kind| line("a", kind)).collect();
            let lines: Vec<_> = lines.iter().collect();
            let name = |blocks| place_of(&lines, blocks).map(|place| place_name(&place));
            assert_eq!(name(false).as_deref(), Ok(of_lines), "{lines:?}");
            assert_eq!(name(true).as_deref(), Ok(of_blocks), "{lines:?}");
        }
    }

    #[test]
    fn marks_the_rows_a_thread_is_on_and_the_one_it_ends_on() {
        use DiffLine::{New, Old};
        let shown = |kind, unit| Shown {
            entity: Some(poorgit_diff::Entity {
                id: "e".into(),
                unit,
            }),
            ..line("a", kind)
        };
        let rows = [
            line("a", Kind::FileHeader),
            line("a", Kind::HunkHeader { new_line: 3 }),
            line("a", Kind::Context { new_line: Some(3) }),
            line(
                "a",
                Kind::Deleted {
                    new_line: 4,
                    old_line: 4,
                },
            ),
            line("a", Kind::Added { new_line: 4 }),
            line("a", Kind::Added { new_line: 5 }),
            line("b", Kind::Added { new_line: 5 }),
            shown(
                Kind::Span {
                    new_lines: Some(1..=9),
                    old_lines: None,
                },
                None,
            ),
            shown(
                Kind::Span {
                    new_lines: Some(5..=6),
                    old_lines: Some(5..=5),
                },
                Some(1),
            ),
        ];
        let marks = |lines| -> String {
            let thread = Thread {
                id: String::new(),
                place: Place {
                    path: "a".into(),
                    lines,
                },
                is_outdated: false,
                code: String::new(),
                is_resolved: false,
                comments: Vec::new(),
            };
            rows.iter()
                .map(|row| match Mark::of(&thread, std::slice::from_ref(row)) {
                    Some(Mark { is_end: true, .. }) => '●',
                    Some(Mark { is_end: false, .. }) => '│',
                    None => '.',
                })
                .collect()
        };
        for (lines, expected) in [
            (None, "●........"),
            (Some((New(4), New(4))), "....●...."),
            (Some((New(3), New(5))), "..│.│●..●"),
            (Some((New(3), New(7))), "..│.││..│"),
            (Some((Old(4), Old(5))), "...│....●"),
            (Some((Old(4), New(4))), "...│●...."),
        ] {
            assert_eq!(marks(lines), expected, "{lines:?}");
        }
    }

    #[test]
    fn refuses_a_comment_on_no_file_or_several() {
        assert_eq!(place_of(&[], false), Err("Select lines to comment on"));
        let files = [line("a", Kind::FileHeader), line("b", Kind::FileHeader)];
        assert_eq!(
            place_of(&files.iter().collect::<Vec<_>>(), false),
            Err("A comment can only be on one file")
        );
    }
}

//! Reading and writing reviews of open pull requests on their forge, and mapping their
//! comments to and from diff rows.

use std::collections::BTreeMap;
use std::ops::{Range, RangeInclusive};
use std::sync::Mutex;

use anyhow::Result;
use poorgit_diff::{DiffLine as Shown, Kind};
use poorgit_git::Repo;
use poorgit_hosting::HostedRepo;
use poorgit_hosting::forge::{Fetched, Forges, HostedRemote};
use poorgit_hosting::pull_request::{
    DiffLine, MergeOffer, Place, Remark, ReviewRequest, Reviewable, Thread, ThreadState, Threads,
    ViewedState,
};

use crate::lock;
use crate::pull_requests::pull_request_line;

/// The open pull requests, and the remote they go into.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Loaded {
    pub remote: String,
    pub pull_requests: Vec<Reviewable>,
}

/// `pull_requests` with each stack together, from the lowest up, where the first of it was.
fn in_stacks(pull_requests: Vec<Reviewable>) -> Vec<Reviewable> {
    let on = |number| {
        let pull_requests = pull_requests.iter().enumerate().rev();
        pull_requests.filter(move |(_, it)| it.stacked_on == Some(number))
    };
    let mut order = Vec::new();
    for (index, pull_request) in pull_requests.iter().enumerate() {
        let lowest = below(&pull_requests, pull_request).last();
        let mut next = vec![lowest.unwrap_or((index, pull_request))];
        while let Some((index, pull_request)) = next.pop() {
            if !order.contains(&index) {
                order.push(index);
                next.extend(on(pull_request.summary.number));
            }
        }
    }
    let mut pull_requests: Vec<_> = pull_requests.into_iter().map(Some).collect();
    order
        .into_iter()
        .filter_map(|index| pull_requests[index].take())
        .collect()
}

/// Those of `pull_requests` below `pull_request` in its stack, down to the lowest, each with its
/// index. Two may each go into the other's branch, so it ends after as many as there are.
fn below<'a>(
    pull_requests: &'a [Reviewable],
    pull_request: &'a Reviewable,
) -> impl Iterator<Item = (usize, &'a Reviewable)> {
    let next = |it: &Reviewable| {
        let number = it.stacked_on?;
        let mut pull_requests = pull_requests.iter().enumerate();
        pull_requests.find(|(_, it)| it.summary.number == number)
    };
    std::iter::successors(next(pull_request), move |(_, it)| next(it)).take(pull_requests.len())
}

/// How many of `pull_requests` are below `pull_request` in its stack.
pub fn stack_depth(pull_requests: &[Reviewable], pull_request: &Reviewable) -> usize {
    below(pull_requests, pull_request).count()
}

/// The tips of a pull request's branches, and the remote to fetch them from.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Commits {
    pub remote: String,
    pub base: String,
    pub head: String,
}

/// Lists the open pull requests into the base remote's repository.
pub fn load(
    repo: &Mutex<Repo>,
    forges: &Forges,
    remotes: Vec<HostedRemote>,
) -> Result<Fetched<Loaded>> {
    forges.fetch_from_base(
        remotes,
        || lock(repo).github_base_remote(),
        |forge, base| {
            Ok(Loaded {
                remote: base.name.clone(),
                pull_requests: in_stacks(forge.reviewable(&base.repo)?),
            })
        },
    )
}

/// Reads the threads and remarks on `pull_request`.
pub fn threads(forges: &Forges, pull_request: &Reviewable) -> Result<Threads> {
    forges.for_repo(&pull_request.repo)?.threads(pull_request)
}

/// Deletes comment `id` of the pending review of `pull_request`, serialized by `reviewing`.
pub fn delete_comment(
    reviewing: &Mutex<()>,
    forges: &Forges,
    pull_request: &Reviewable,
    id: &str,
) -> Result<()> {
    let _one_at_a_time = lock(reviewing);
    forges
        .for_repo(&pull_request.repo)?
        .delete_pending_comment(pull_request, id)
}

/// Sends `request` to its forge, serialized by `reviewing`.
pub fn review(reviewing: &Mutex<()>, forges: &Forges, request: &ReviewRequest) -> Result<()> {
    let _one_at_a_time = lock(reviewing);
    forges.for_repo(&request.pull_request.repo)?.review(request)
}

/// What can be done about merging `pull_request`, or why it can't be merged as it is.
pub fn merges(forges: &Forges, pull_request: &Reviewable) -> Result<MergeOffer> {
    forges.for_repo(&pull_request.repo)?.merges(pull_request)
}

/// Which files of `pull_request` the user has viewed, by path.
pub fn viewed_files(
    forges: &Forges,
    pull_request: &Reviewable,
) -> Result<BTreeMap<String, ViewedState>> {
    forges
        .for_repo(&pull_request.repo)?
        .viewed_files(pull_request)
}

/// Marks the files of `pull_request` at `paths` as viewed, or as not `viewed`, serialized by
/// `reviewing`, so that the last mark asked for is the one that stays.
pub fn mark_viewed(
    reviewing: &Mutex<()>,
    forges: &Forges,
    pull_request: &Reviewable,
    paths: &[String],
    viewed: bool,
) -> Result<()> {
    let _one_at_a_time = lock(reviewing);
    forges
        .for_repo(&pull_request.repo)?
        .mark_viewed(pull_request, paths, viewed)
}

/// The file of the image at `url` in the text of a pull request into `repo`.
pub fn image(forges: &Forges, repo: &HostedRepo, url: &str) -> Result<Vec<u8>> {
    forges.for_repo(repo)?.image(repo, url)
}

/// What a pull request's comments list holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Item<'a> {
    Remark(&'a Remark),
    Thread(&'a Thread),
}

/// The remarks on the pull request, then the threads by where they are in it.
pub fn items(threads: &Threads) -> Vec<Item<'_>> {
    let mut by_place: Vec<_> = threads.threads.iter().collect();
    by_place.sort_by_key(|thread| {
        let line = thread.place.lines.map(|(_, last)| match last {
            DiffLine::New(line) | DiffLine::Old(line) => line,
        });
        (&thread.place.path, line)
    });
    let remarks = threads.remarks.iter().map(Item::Remark);
    remarks
        .chain(by_place.into_iter().map(Item::Thread))
        .collect()
}

/// Where a comment on the rows showing `lines` goes. One on a selection `of_blocks`, of change
/// units or entities, is on their new lines, or where they only delete, their old ones: starting
/// from a deletion would take in its neighbours' changes too, as git groups the deletions first.
pub fn place_of(lines: &[&Shown], of_blocks: bool) -> Result<Place, &'static str> {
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

/// The lines of the diff to show `thread` under: those it is on, with some before where they are
/// few, and the last where they are many. GitHub gives them down to the last it is on.
pub fn code_of(thread: &Thread) -> Vec<&str> {
    let on = match thread.place.lines {
        Some((DiffLine::New(first), DiffLine::New(last)))
        | Some((DiffLine::Old(first), DiffLine::Old(last))) => last.saturating_sub(first) + 1,
        _ => 1,
    };
    let shown = usize::try_from(on).unwrap_or(usize::MAX).clamp(4, 12);
    let lines: Vec<_> = thread
        .code
        .lines()
        .filter(|line| !line.starts_with("@@"))
        .collect();
    lines[lines.len().saturating_sub(shown)..].to_vec()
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

/// `place` as GitHub names lines, such as `src/a.rs R9-R10`.
pub fn place_name(place: &Place) -> String {
    let name = |line| match line {
        DiffLine::New(line) => format!("R{line}"),
        DiffLine::Old(line) => format!("L{line}"),
    };
    let path = &place.path;
    match place.lines {
        None => path.clone(),
        Some((first, last)) if first == last => format!("{path} {}", name(first)),
        Some((first, last)) => format!("{path} {}-{}", name(first), name(last)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use poorgit_hosting::pull_request::{PullRequest, State};
    use pretty_assertions::assert_eq;

    fn line(path: &str, kind: Kind) -> Shown {
        Shown {
            path: path.into(),
            kind,
            entity: None,
        }
    }

    #[test]
    fn lists_a_stack_together_from_the_lowest_up() -> Result<()> {
        let pull_requests = |stacks: &[(u64, Option<u64>)]| -> Result<Vec<Reviewable>> {
            let remote = "git@github.com:me/repo.git";
            let repo = poorgit_hosting::HostedRepo::of_remote(remote, &BTreeMap::new())?;
            let pull_request = |&(number, stacked_on)| Reviewable {
                repo: repo.clone(),
                id: String::new(),
                summary: PullRequest {
                    head_ref_name: String::new(),
                    head_owner: String::new(),
                    number,
                    title: String::new(),
                    state: State::Open,
                    checks: None,
                    url: String::new(),
                    provider: poorgit_hosting::Provider::GitHub,
                },
                author: String::new(),
                body: String::new(),
                base_ref_name: String::new(),
                stacked_on,
                base: String::new(),
                head: String::new(),
                conflicts: None,
                auto_merge: false,
                pending: 0,
            };
            Ok(stacks.iter().map(pull_request).collect())
        };
        let listed = |stacks: &[(u64, Option<u64>)]| -> Result<Vec<(u64, usize)>> {
            let listed = in_stacks(pull_requests(stacks)?);
            Ok(listed
                .iter()
                .map(|it| (it.summary.number, stack_depth(&listed, it)))
                .collect())
        };
        assert_eq!(
            listed(&[
                (9, None),
                (3, Some(2)),
                (8, None),
                (1, None),
                (4, Some(1)),
                (2, Some(1)),
            ])?,
            [(9, 0), (1, 0), (4, 1), (2, 1), (3, 2), (8, 0)],
            "where the one updated last was"
        );
        let numbers: Vec<_> = listed(&[(1, Some(2)), (2, Some(1)), (3, None)])?
            .into_iter()
            .map(|(number, _)| number)
            .collect();
        assert_eq!(numbers.len(), 3, "each once, even of two on each other");
        Ok(())
    }

    #[test]
    fn shows_a_thread_under_the_last_lines_of_its_hunk() {
        use DiffLine::{New, Old};
        let hunk: String = (1..=20).map(|line| format!("\n+{line}")).collect();
        let first = |lines| {
            let thread = Thread {
                id: String::new(),
                place: Place {
                    path: "a".into(),
                    lines,
                },
                is_outdated: false,
                code: format!("@@ -0,0 +1,20 @@{hunk}"),
                is_resolved: false,
                comments: Vec::new(),
            };
            code_of(&thread).first().map(ToString::to_string)
        };
        assert_eq!(first(Some((New(20), New(20)))).as_deref(), Some("+17"));
        assert_eq!(first(Some((New(13), New(20)))).as_deref(), Some("+13"));
        assert_eq!(first(Some((New(1), New(20)))).as_deref(), Some("+9"));
        assert_eq!(first(Some((Old(1), New(20)))).as_deref(), Some("+17"));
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

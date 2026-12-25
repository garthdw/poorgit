//! Reading and writing reviews of open pull requests on their forge, and mapping their
//! comments to and from diff rows.

use std::borrow::Borrow;
use std::collections::BTreeMap;
use std::ops::{Range, RangeInclusive};
use std::path::Path;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{Result, bail, ensure};
use poorgit_diff::{DiffLine as Shown, Kind};
use poorgit_git::Repo;
use poorgit_hosting::HostedRepo;
use poorgit_hosting::forge::{Fetched, Forges, HostedRemote};
use poorgit_hosting::pull_request::{
    Cache, DiffLine, MergeOffer, Place, Remark, ReviewRequest, Reviewable, StackLink, StackMember,
    StackTop, Thread, ThreadState, Threads, ViewedState,
};
use serde::{Deserialize, Serialize};

use crate::lock;
use crate::pull_requests::{log_cache_error, pull_request_line};

/// The open pull requests, and the remote they go into.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Loaded {
    pub remote: String,
    pub pull_requests: Vec<Reviewable>,
}

/// `pull_requests` with each stack together, from the lowest up, where the first of it was, and
/// those based on another's branch after it.
fn in_stacks(mut pull_requests: Vec<Reviewable>) -> Vec<Reviewable> {
    let mut order = Vec::new();
    for pull_request in &pull_requests {
        let own = stack_of(&pull_requests, pull_request);
        let lowest = below(&pull_requests, &own).pop().unwrap_or(own);
        let mut next = vec![lowest];
        while let Some(stack) = next.pop() {
            let numbers = stack.iter().map(|it| it.summary.number);
            if numbers.clone().any(|number| order.contains(&number)) {
                continue;
            }
            order.extend(numbers.clone());
            // Those on the highest come first, right under it.
            for number in numbers {
                let based = pull_requests.iter().rev();
                let based = based.filter(|it| it.based_on == Some(number));
                next.extend(based.map(|it| stack_of(&pull_requests, it)));
            }
        }
    }
    pull_requests.sort_by_key(|it| order.iter().position(|number| *number == it.summary.number));
    pull_requests
}

/// Those of `pull_requests` in the stack of `pull_request`, from the lowest up: it alone if it is
/// in none.
fn stack_of<'a>(
    pull_requests: &'a [Reviewable],
    pull_request: &'a Reviewable,
) -> Vec<&'a Reviewable> {
    let Some(own) = &pull_request.stack else {
        return vec![pull_request];
    };
    let entries = pull_requests.iter().filter_map(|it| {
        let entry = it.stack.as_ref()?;
        (entry.number == own.number).then_some((entry.position, it))
    });
    let mut entries: Vec<_> = entries.collect();
    entries.sort_by_key(|(position, _)| *position);
    entries.into_iter().map(|(_, it)| it).collect()
}

/// The stacks of `pull_requests`, each perhaps of one, that `stack` is based on, down to the
/// lowest.
fn below<'a>(
    pull_requests: &'a [Reviewable],
    stack: &[&'a Reviewable],
) -> Vec<Vec<&'a Reviewable>> {
    let mut seen = stack.to_vec();
    let mut below = Vec::new();
    let mut lowest = stack.first().copied();
    while let Some(number) = lowest.and_then(|it| it.based_on)
        && let Some(on) = pull_requests.iter().find(|it| it.summary.number == number)
        // Two may each go into the other's branch.
        && !seen.contains(&on)
    {
        let stack = stack_of(pull_requests, on);
        seen.extend(&stack);
        lowest = stack.first().copied();
        below.push(stack);
    }
    below
}

/// How a pull request is drawn in the list, next to those it goes with.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ListPlace {
    /// How many columns are empty before it.
    pub indent: usize,
    /// Whether it is under the one whose branch it goes into, without being in a stack with it.
    pub is_based: bool,
    /// The number of that one, where others of its stack are between them.
    pub on: Option<u64>,
    /// None where no other of its stack is listed.
    pub rail: Option<Rail>,
}

/// The part of the line that joins a stack, whose lowest is listed first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rail {
    Lowest,
    Middle,
    Highest,
}

/// The place of `pull_request` in the list of `pull_requests`, which `load` put in order.
pub fn place_in_list(pull_requests: &[Reviewable], pull_request: &Reviewable) -> ListPlace {
    let stack = stack_of(pull_requests, pull_request);
    let below = below(pull_requests, &stack);
    let is_at = |end: Option<&&Reviewable>| end.is_some_and(|it| *it == pull_request);
    let is_lowest = is_at(stack.first());
    let is_based = is_lowest && !below.is_empty();
    // The mark of each that is based on another, and the rail of each stack.
    let columns: usize = below.iter().map(|it| 1 + usize::from(it.len() > 1)).sum();
    let highest_below = below.first().and_then(|it| it.last());
    ListPlace {
        indent: columns - usize::from(is_based),
        is_based,
        on: pull_request.based_on.filter(|number| {
            is_based && highest_below.is_some_and(|it| it.summary.number != *number)
        }),
        rail: (stack.len() > 1).then(|| match () {
            () if is_lowest => Rail::Lowest,
            () if is_at(stack.last()) => Rail::Highest,
            () => Rail::Middle,
        }),
    }
}

/// Whether `pull_request` looks from `listed` as if it can be put in a stack. Its hosting service
/// may know better by now, or of others that aren't listed.
pub fn can_stack(listed: &[Reviewable], pull_request: &Reviewable) -> bool {
    let below = |it: &Reviewable| {
        let on = it.based_on;
        Ok(on.and_then(|on| listed.iter().find(|it| it.summary.number == on)))
    };
    stack_link(pull_request, below).is_ok()
}

/// How to put `pull_request` in a stack with those that it builds on, down to the lowest, or to the
/// stack that they build on. `below` gives the open one that another builds on. Fails with why its
/// hosting service wouldn't.
fn stack_link<T: Borrow<Reviewable>>(
    pull_request: T,
    mut below: impl FnMut(&Reviewable) -> Result<Option<T>>,
) -> Result<StackLink> {
    let number = pull_request.borrow().summary.number;
    ensure!(
        pull_request.borrow().stack.is_none(),
        "#{number} is in a stack already"
    );
    let mut lowest = pull_request;
    let mut above: Vec<T> = Vec::new();
    let mut top = None;
    while let Some(found) = below(lowest.borrow())? {
        let on = found.borrow().summary.number;
        if let Some(entry) = &found.borrow().stack {
            ensure!(
                entry.position == entry.size,
                "#{} builds on #{on}, and only the highest of a stack can be built on",
                lowest.borrow().summary.number
            );
            top = Some((on, entry.clone()));
            break;
        }
        above.push(std::mem::replace(&mut lowest, found));
        ensure!(
            above.iter().all(|it| it.borrow().summary.number != on),
            "#{on} builds on itself"
        );
    }
    ensure!(
        !above.is_empty() || top.is_some(),
        "#{number} doesn't build on another open pull request. Select the highest one to stack"
    );
    let linked = || (above.iter().chain([&lowest])).map(Borrow::borrow);
    for it in linked() {
        let number = it.summary.number;
        ensure!(
            !it.is_from_fork(),
            "#{number} is from a fork, which can't be in a stack"
        );
        ensure!(
            !it.auto_merge,
            "#{number} is set to merge when it is ready. Turn that off to stack it"
        );
    }
    Ok(StackLink {
        base: (top.as_ref())
            .map_or(&lowest.borrow().base_ref_name, |(_, entry)| &entry.base)
            .clone(),
        on: top.map(|(pull_request, entry)| StackTop {
            stack: entry.number,
            pull_request,
            position: entry.position,
        }),
        pull_requests: (linked().rev())
            .map(|it| StackMember {
                number: it.summary.number,
                title: it.summary.title.clone(),
            })
            .collect(),
    })
}

/// The tips of a pull request's branches, and the remote to fetch them from.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Commits {
    pub remote: String,
    pub base: String,
    pub head: String,
}

/// Reads and writes the reviews of the pull requests on the forges enabled.
pub(crate) struct Reviews {
    forges: Forges,
    /// The hosting service of each domain that its name doesn't tell.
    services: BTreeMap<String, String>,
    cache: Option<Cache<Loaded>>,
    /// Whether the pull requests have been asked for, after which those cached are older than
    /// what the frontend has.
    has_loaded: AtomicBool,
    /// Held while a comment, review or mark is sent: GitHub allows one pending review, which two
    /// comments sent at once would both try to start.
    sending: Mutex<()>,
}

impl Reviews {
    pub(crate) fn new(
        forges: Forges,
        services: BTreeMap<String, String>,
        cache: Option<Cache<Loaded>>,
    ) -> Self {
        Self {
            forges,
            services,
            cache,
            has_loaded: AtomicBool::new(false),
            sending: Mutex::new(()),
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
        let remotes = self.remotes(&mut lock(head_repo))?;
        self.forges.fetch_from_base(
            remotes,
            || lock(repo).github_base_remote(),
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
                    log_cache_error(cache.save(workdir, loaded.clone()));
                }
                Ok(loaded)
            },
        )
    }

    /// The pull requests cached for `workdir`, unless they go into another repository than `base`,
    /// as after the user chose another base remote or changed its URL.
    fn cached(&self, workdir: &Path, base: &HostedRemote) -> Option<Loaded> {
        let cached = log_cache_error(self.cache.as_ref()?.load(workdir))??;
        let mut pull_requests = cached.pull_requests.iter();
        let is_of_base = cached.remote == base.name && pull_requests.all(|it| it.repo == base.repo);
        is_of_base.then_some(cached)
    }

    /// The remotes on an enabled forge.
    fn remotes(&self, repo: &mut Repo) -> Result<Vec<HostedRemote>> {
        repo.reopen()?;
        let remotes = repo.remote_urls();
        let remotes = (remotes.iter()).map(|(name, url)| (name.as_str(), url.as_str()));
        Ok(self.forges.remotes(remotes, &self.services))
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
    pub(crate) fn stack_link(&self, pull_request: &Reviewable) -> Result<StackLink> {
        let forge = self.forges.for_repo(&pull_request.repo)?;
        let first = forge.builds_on(pull_request)?;
        let selected = first.pull_request.clone();
        let mut first = Some(first);
        stack_link(selected, |it| {
            let found = match first.take() {
                Some(first) => first,
                None => forge.builds_on(it)?,
            };
            let number = it.summary.number;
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
    use poorgit_hosting::pull_request::{PullRequest, StackEntry, State};
    use pretty_assertions::assert_eq;

    fn line(path: &str, kind: Kind) -> Shown {
        Shown {
            path: path.into(),
            kind,
            entity: None,
        }
    }

    /// The number of a pull request, the one it is based on, and the number of its stack and its
    /// position there.
    type Given = (u64, Option<u64>, Option<(u64, usize)>);

    fn listed(pull_requests: &[Given]) -> Result<Vec<Reviewable>> {
        let remote = "git@github.com:me/repo.git";
        let repo = poorgit_hosting::HostedRepo::of_remote(remote, &BTreeMap::new())?;
        let pull_request = |&(number, based_on, stack): &Given| Reviewable {
            repo: repo.clone(),
            id: String::new(),
            summary: PullRequest {
                head_ref_name: String::new(),
                head_owner: "me".into(),
                number,
                title: String::new(),
                state: State::Open,
                checks: None,
                url: String::new(),
                provider: poorgit_hosting::Provider::GitHub,
            },
            author: String::new(),
            body: String::new(),
            base_ref_name: "main".into(),
            based_on,
            stack: stack.map(|(number, position)| StackEntry {
                number,
                base: String::new(),
                position,
                size: 4,
            }),
            base: String::new(),
            base_tip: String::new(),
            head: String::new(),
            conflicts: None,
            auto_merge: false,
            pending: 0,
            reviewed: None,
        };
        Ok(in_stacks(pull_requests.iter().map(pull_request).collect()))
    }

    /// The list of `pull_requests`, each as its marks and its number.
    fn rows(pull_requests: &[Given]) -> Result<Vec<String>> {
        let listed = listed(pull_requests)?;
        let row = |it| {
            let place = place_in_list(&listed, it);
            let rail = place.rail.map_or("", |rail| match rail {
                Rail::Lowest => "┌",
                Rail::Middle => "│",
                Rail::Highest => "└",
            });
            format!(
                "{}{}{rail}{}{}",
                " ".repeat(place.indent),
                if place.is_based { "↳" } else { "" },
                it.summary.number,
                place.on.map_or(String::new(), |on| format!(" on {on}")),
            )
        };
        Ok(listed.iter().map(row).collect())
    }

    #[test]
    fn lists_one_under_the_one_it_is_based_on() -> Result<()> {
        assert_eq!(
            rows(&[
                (9, None, None),
                (3, Some(2), None),
                (8, None, None),
                (1, None, None),
                (4, Some(1), None),
                (2, Some(1), None),
            ])?,
            ["9", "1", "↳4", "↳2", " ↳3", "8"],
            "where the one updated last was"
        );
        assert_eq!(
            rows(&[(1, Some(2), None), (2, Some(1), None), (3, None, None)])?.len(),
            3,
            "each once, even of two on each other"
        );
        Ok(())
    }

    #[test]
    fn joins_a_stack_from_the_lowest_up() -> Result<()> {
        assert_eq!(
            rows(&[
                (10, Some(7), None),
                (15, Some(9), None),
                (9, None, Some((1, 3))),
                (14, None, Some((2, 2))),
                (7, None, Some((1, 1))),
                (12, Some(11), None),
                (8, None, Some((1, 2))),
                (11, None, None),
                (13, Some(12), Some((2, 1))),
            ])?,
            [
                "┌7",
                "│8",
                "└9",
                " ↳15",
                " ↳10 on 7",
                "11",
                "↳12",
                " ↳┌13",
                "  └14"
            ]
        );
        assert_eq!(
            rows(&[(9, None, Some((1, 4))), (7, None, Some((1, 2)))])?,
            ["┌7", "└9"],
            "without those that aren't listed"
        );
        assert_eq!(
            rows(&[(5, Some(9), None), (9, None, Some((1, 4)))])?,
            ["9", "↳5"],
            "without a rail for one alone"
        );
        Ok(())
    }

    #[test]
    fn links_a_pull_request_with_those_that_it_builds_on() -> Result<()> {
        let mut pull_requests = listed(&[
            (1, None, None),
            (2, Some(1), None),
            (3, Some(2), None),
            (4, None, Some((9, 3))),
            (5, None, Some((9, 4))),
            (6, Some(5), None),
            (7, Some(6), None),
            (8, Some(4), None),
            (10, Some(11), None),
            (11, Some(10), None),
        ])?;
        let link = |pull_requests: &[Reviewable], number| {
            let selected = pull_requests.iter().find(|it| it.summary.number == number);
            let selected = selected.ok_or("not listed")?;
            let below = |it: &Reviewable| {
                let on = it.based_on;
                Ok(on.and_then(|on| pull_requests.iter().find(|it| it.summary.number == on)))
            };
            let link = stack_link(selected, below).map_err(|error| error.to_string());
            assert_eq!(can_stack(pull_requests, selected), link.is_ok());
            link.map(|link| {
                let on = link.on.as_ref().map(|top| (top.stack, top.pull_request));
                (link.numbers(), on)
            })
        };
        assert_eq!(link(&pull_requests, 3), Ok((vec![1, 2, 3], None)));
        assert_eq!(
            link(&pull_requests, 2),
            Ok((vec![1, 2], None)),
            "without those on it"
        );
        assert_eq!(link(&pull_requests, 7), Ok((vec![6, 7], Some((9, 5)))));
        for (number, why) in [
            (
                1,
                "#1 doesn't build on another open pull request. Select the highest one to stack",
            ),
            (5, "#5 is in a stack already"),
            (
                8,
                "#8 builds on #4, and only the highest of a stack can be built on",
            ),
            (10, "#10 builds on itself"),
        ] {
            assert_eq!(link(&pull_requests, number), Err(why.into()));
        }

        for it in &mut pull_requests {
            it.auto_merge = matches!(it.summary.number, 1 | 5);
        }
        assert_eq!(
            link(&pull_requests, 3),
            Err("#1 is set to merge when it is ready. Turn that off to stack it".into())
        );
        assert!(
            link(&pull_requests, 6).is_ok(),
            "#5 is in the stack already"
        );
        for it in &mut pull_requests {
            it.summary.head_owner = if it.summary.number == 6 { "fork" } else { "ME" }.into();
        }
        assert_eq!(
            link(&pull_requests, 6),
            Err("#6 is from a fork, which can't be in a stack".into())
        );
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

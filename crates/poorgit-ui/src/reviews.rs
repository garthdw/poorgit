//! The open pull requests to review, and the commits their diffs are between
//! (`docs/contributing/internals/pull-requests.md`).

use std::collections::HashMap;

use poorgit_diff::{DiffLine as Shown, Kind};
use poorgit_hosting::github::DiffLine;
use poorgit_hosting::review::{Place, Reviewable};

use crate::list::Listed;
use crate::pull_requests::github_line;

/// The open pull requests, and the remote they go into.
#[derive(Debug, Clone, PartialEq, Eq)]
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

#[derive(Debug, Default)]
pub struct Reviews {
    pub list: Listed<Reviewable>,
    remote: String,
    loading: bool,
    /// Whether to load them again once loaded, as what was asked for may be out of date.
    again: bool,
    /// Where the diff of each pull request selected so far starts, or why that can't be found.
    merge_bases: HashMap<Commits, Result<String, String>>,
    /// Only one is fetched at a time, so that moving through the list fetches just the ones
    /// stopped at.
    fetching: Option<Commits>,
}

impl Reviews {
    /// Whether to load the pull requests now: if they are being loaded already, `loaded` says to
    /// do so again.
    pub fn start_loading(&mut self) -> bool {
        self.again = std::mem::replace(&mut self.loading, true);
        !self.again
    }

    /// Whether the list has nothing to show yet, rather than nothing to review.
    pub fn awaits_list(&self) -> bool {
        self.loading && self.list.items.is_empty()
    }

    /// Takes the pull requests loaded, for a view `height` rows tall, or none if they couldn't
    /// be, and says whether to load them again.
    pub fn loaded(&mut self, loaded: Option<Loaded>, height: usize) -> bool {
        self.loading = false;
        self.merge_bases.retain(|_, merge_base| merge_base.is_ok());
        if let Some(loaded) = loaded {
            self.remote = loaded.remote;
            self.list
                .set_keeping(loaded.pull_requests, height, |it| it.pull_request.number);
        }
        std::mem::take(&mut self.again)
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

    /// The commits to fetch now, if the selected pull request's haven't been.
    pub fn start_fetching(&mut self) -> Option<Commits> {
        if self.fetching.is_some() || self.selected_merge_base().is_some() {
            return None;
        }
        self.fetching = self.selected_commits();
        self.fetching.clone()
    }

    pub fn fetched(&mut self, commits: Commits, merge_base: Result<String, String>) {
        self.fetching = None;
        self.merge_bases.insert(commits, merge_base);
    }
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
        kind => github_line(kind).map(|line| (line, line)),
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
    fn refuses_a_comment_on_no_file_or_several() {
        assert_eq!(place_of(&[], false), Err("Select lines to comment on"));
        let files = [line("a", Kind::FileHeader), line("b", Kind::FileHeader)];
        assert_eq!(
            place_of(&files.iter().collect::<Vec<_>>(), false),
            Err("A comment can only be on one file")
        );
    }
}

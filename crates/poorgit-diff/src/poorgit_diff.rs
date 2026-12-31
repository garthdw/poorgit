//! What each row of a rendered diff stands for: which file, and which of its lines.

mod alignment;
mod custom_patch;
mod patch;
pub mod selection;
mod unified;

use std::collections::HashMap;
use std::ops::{Range, RangeInclusive};

use osc1717e::{LineKind, Record};

/// A line of a file's diff that a row shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiffLine {
    /// Relative to the repo root, unless a renderer stated it otherwise.
    pub path: String,
    pub kind: Kind,
    /// The entity, and its change unit, that the renderer says the row belongs to.
    pub entity: Option<Entity>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Kind {
    FileHeader,
    /// `new_line` is the hunk's first line in the new file, 0 for a whole-file deletion.
    HunkHeader {
        new_line: u32,
    },
    /// `new_line` is `None` on a row the renderer only places in a unit or entity: a line git
    /// sees as unchanged that the unit still stages, or a member shown elsewhere standing in an
    /// entity added or deleted whole.
    Context {
        new_line: Option<u32>,
    },
    Added {
        new_line: u32,
    },
    /// Consecutive deletions share the new file's line they sit before and differ in the old
    /// file's.
    Deleted {
        new_line: u32,
        old_line: u32,
    },
    /// Stands for every change line in its ranges: additions by the new file's lines, deletions
    /// by the old file's. At least one range is present.
    Span {
        new_lines: Option<RangeInclusive<u32>>,
        old_lines: Option<RangeInclusive<u32>>,
    },
    /// `\ No newline at end of file`
    NoNewline,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entity {
    pub id: String,
    /// 1-based; `None` for a row outside every unit, such as the entity's header.
    pub unit: Option<u32>,
}

/// What stays the same about a diff line when the same diff is rendered again differently, to
/// find it by in the new rendering.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Place {
    path: String,
    at: At,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum At {
    // A file's header and the first line of the file it heads are not the same place.
    FileHeader,
    HunkHeader(u32),
    // An addition and the context line it becomes when whitespace stops counting are the same
    // place, so a line is placed by its number alone: the new file's, or the old file's for a
    // deletion, which shares the new file's with its neighbours.
    New(u32),
    Old(u32),
    // A span is placed by all it stands for: an entity's header and the unit that opens it may
    // start on the same line. Both cover the same lines when that unit is the entity's only
    // change, so a unit's span is told apart by being in one, not by its number, which staging
    // another unit before it changes.
    Span {
        new_lines: Option<RangeInclusive<u32>>,
        old_lines: Option<RangeInclusive<u32>>,
        in_unit: bool,
    },
}

impl DiffLine {
    /// `None` for a row that is no line of the file to look for: the `\ No newline` marker, or a
    /// row only placed in a unit or entity.
    pub fn place(&self) -> Option<Place> {
        let at = match &self.kind {
            Kind::FileHeader => At::FileHeader,
            Kind::HunkHeader { new_line } => At::HunkHeader(*new_line),
            Kind::Context {
                new_line: Some(new_line),
            }
            | Kind::Added { new_line } => At::New(*new_line),
            Kind::Deleted { old_line, .. } => At::Old(*old_line),
            Kind::Span {
                new_lines: None,
                old_lines: None,
            }
            | Kind::Context { new_line: None }
            | Kind::NoNewline => return None,
            Kind::Span {
                new_lines,
                old_lines,
            } => At::Span {
                new_lines: new_lines.clone(),
                old_lines: old_lines.clone(),
                in_unit: self
                    .entity
                    .as_ref()
                    .is_some_and(|entity| entity.unit.is_some()),
            },
        };
        Some(Place {
            path: self.path.clone(),
            at,
        })
    }

    /// For a span, the places of the change lines it stands for, where a renderer showing them
    /// one by one has them; none for any other line.
    pub fn covered_places(&self) -> Vec<Place> {
        if !matches!(self.kind, Kind::Span { .. }) {
            return Vec::new();
        }
        self.change_lines()
            .into_iter()
            .map(|ChangeLine { line, deleted }| Place {
                path: self.path.clone(),
                at: if deleted {
                    At::Old(line)
                } else {
                    At::New(line)
                },
            })
            .collect()
    }
}

pub use alignment::{AlignedRow, Alignment};
pub use custom_patch::{CustomPatch, FileInPatch, ToggledFile};
pub use patch::ChangeLine;

/// Where line `line` of a file is after the changes `diff` makes to it, which is of the file alone
/// and without context, as lazygit's `AdjustLineNumber`.
pub fn line_after(diff: &str, line: u32) -> u32 {
    patch::Patch::parse_text(diff).map_or(line, |patch| patch.line_after(line))
}

/// The file to open for `row` of a rendering's `lines`, and the new file's line to open it at: none
/// for the file's header. A side-by-side row leads with the deletion, which is where the whole
/// block is in the new file, so the line the new file has goes before it.
pub fn line_to_edit(lines: &[Vec<DiffLine>], row: usize) -> Option<(&str, Option<u32>)> {
    let shown = lines.get(row)?;
    let line = shown
        .iter()
        .find(|line| !matches!(line.kind, Kind::Deleted { .. }) && line.new_line().is_some())
        .or(shown.first())?;
    if line.kind == Kind::FileHeader {
        return Some((&line.path, None));
    }
    let new_line = line.new_line().or_else(|| {
        lines
            .iter()
            .enumerate()
            .filter_map(|(other, lines)| {
                let same_file = lines.iter().filter(|other| other.path == line.path);
                // A deletion is before the line below it.
                let distance = (other.abs_diff(row), other < row);
                Some((distance, same_file.filter_map(DiffLine::new_line).next()?))
            })
            .min()
            .map(|(_, new_line)| new_line)
    });
    Some((&line.path, new_line))
}

impl DiffLine {
    /// The new file's line the row is at, if it says.
    fn new_line(&self) -> Option<u32> {
        match &self.kind {
            Kind::HunkHeader { new_line }
            | Kind::Added { new_line }
            | Kind::Deleted { new_line, .. } => Some(*new_line),
            Kind::Context { new_line } => *new_line,
            Kind::Span { new_lines, .. } => new_lines.as_ref().map(|lines| *lines.start()),
            Kind::FileHeader | Kind::NoNewline => None,
        }
    }

    /// The numbers a renderer may print beside the line.
    pub fn numbers(&self) -> impl Iterator<Item = u32> {
        let old_line = match self.kind {
            Kind::Deleted { old_line, .. } => Some(old_line),
            _ => None,
        };
        old_line.into_iter().chain(self.new_line())
    }

    /// The change lines of the file the row stands for: its own, or every one a span covers.
    pub fn change_lines(&self) -> Vec<ChangeLine> {
        let lines = |range: &Option<RangeInclusive<u32>>, deleted| {
            range
                .clone()
                .into_iter()
                .flatten()
                .map(move |line| ChangeLine { line, deleted })
        };
        match &self.kind {
            Kind::Added { new_line } => vec![ChangeLine {
                line: *new_line,
                deleted: false,
            }],
            Kind::Deleted { old_line, .. } => vec![ChangeLine {
                line: *old_line,
                deleted: true,
            }],
            Kind::Span {
                new_lines,
                old_lines,
            } => lines(new_lines, false)
                .chain(lines(old_lines, true))
                .collect(),
            _ => Vec::new(),
        }
    }
}

/// Some lines of a file's diff, changed or not.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FileLines {
    pub path: String,
    pub changes: Vec<ChangeLine>,
    /// The unchanged ones, by their lines in the new file.
    pub context: Vec<u32>,
}

impl FileLines {
    /// The lines `lines` are, by file. One that is no line of its file, such as its header, only
    /// stands for the file.
    pub fn of<'a>(lines: impl IntoIterator<Item = &'a DiffLine>) -> Vec<Self> {
        let mut files: Vec<Self> = Vec::new();
        for line in lines {
            let index = files.iter().position(|file| file.path == line.path);
            let index = index.unwrap_or_else(|| {
                files.push(Self {
                    path: line.path.clone(),
                    ..Self::default()
                });
                files.len() - 1
            });
            files[index].changes.extend(line.change_lines());
            if let Kind::Context {
                new_line: Some(new_line),
            } = line.kind
            {
                files[index].context.push(new_line);
            }
        }
        files
    }

    /// The files among those of `lines` that they change.
    pub fn of_changes<'a>(lines: impl IntoIterator<Item = &'a DiffLine>) -> Vec<Self> {
        let mut files = Self::of(lines);
        files.retain(|file| !file.changes.is_empty());
        files
    }

    /// Whether it is of some lines, rather than the file alone.
    pub fn has_lines(&self) -> bool {
        !self.changes.is_empty() || !self.context.is_empty()
    }

    /// The lines in words, such as `lines 3-5`: the new file's, or the old one's if all are
    /// deleted. Nothing for the file alone.
    pub fn describe(&self) -> String {
        let of_changes = |deleted| {
            let changes = self.changes.iter();
            changes
                .filter(move |change| change.deleted == deleted)
                .map(|change| change.line)
        };
        let range = |lines: &mut dyn Iterator<Item = u32>| {
            let first = lines.next()?;
            let (first, last) = lines.fold((first, first), |(first, last), line| {
                (first.min(line), last.max(line))
            });
            Some(if first == last {
                format!("line {first}")
            } else {
                format!("lines {first}-{last}")
            })
        };
        let new = range(&mut of_changes(false).chain(self.context.iter().copied()));
        new.or_else(|| Some(format!("deleted {}", range(&mut of_changes(true))?)))
            .unwrap_or_default()
    }

    /// The lines as `diff`, the file's as git prints it without colour, has them, with any
    /// between them. `None` when it has none of them, so isn't the one they are of.
    pub fn excerpt(&self, diff: &str) -> Option<String> {
        if !self.has_lines() {
            return Some(String::new());
        }
        let diff: Vec<&str> = diff.lines().collect();
        let excerpt = patch::Patch::parse(&diff)?.excerpt(|line| self.has(line));
        Some(excerpt.to_text()).filter(|excerpt| !excerpt.is_empty())
    }

    fn has(&self, line: &patch::NumberedLine) -> bool {
        match line.kind {
            patch::LineKind::Added => self.changes.contains(&ChangeLine {
                line: line.new_line,
                deleted: false,
            }),
            patch::LineKind::Deleted => self.changes.contains(&ChangeLine {
                line: line.old_line,
                deleted: true,
            }),
            patch::LineKind::Context => self.context.contains(&line.new_line),
            _ => false,
        }
    }
}

/// The lines of `files` to copy, from the plain diff each comes with: a patch if it is of several
/// files, of hunks apart or `as_patch`, and otherwise the lines as they are in the file. `None`
/// when a diff has none of its file's lines, so isn't the one they are of.
pub fn text_to_copy(files: &[(&FileLines, String)], as_patch: bool) -> Option<String> {
    let files: Vec<_> = (files.iter())
        .filter(|(lines, _)| lines.has_lines())
        .collect();
    let mut patches = Vec::new();
    for (lines, diff) in &files {
        let patch = patch::Patch::parse_text(diff)?.excerpt_with_header(|line| lines.has(line));
        patches.push(Some(patch).filter(|patch| !patch.is_empty())?);
    }
    if let [patch] = patches.as_slice()
        && !as_patch
        && let Some(text) = patch.to_plain_text()
    {
        return Some(text);
    }
    Some(patches.iter().map(patch::Patch::to_text).collect())
}

/// How to put some change lines of a file into the index, or take them out of it.
#[derive(Debug, PartialEq, Eq)]
pub enum Staging {
    /// The lines are every change of the file's diff, so the file itself is staged or unstaged:
    /// applying a deleted file's diff line by line would leave it empty in the index rather than
    /// deleted, and taking an added file's out would leave it empty rather than untracked.
    WholeFile,
    /// The patch to apply to the index.
    Lines(String),
}

/// What stages `lines` of the file at `path`, from `diff`, its diff as git prints it without
/// colour: the working tree's diff, to apply as it is, or the index's, to apply with `git apply
/// --reverse` if `reverse`. `None` when the diff has none of the lines, so isn't the one they
/// were selected in.
pub fn staging(diff: &str, lines: &[ChangeLine], path: &str, reverse: bool) -> Option<Staging> {
    let patch = patch::Patch::parse_text(diff)?;
    let included = patch.change_line_indices(lines);
    if included.is_empty() {
        return None;
    }
    if included.len() == patch.change_count() {
        return Some(Staging::WholeFile);
    }
    Some(Staging::Lines(
        patch.select(&included, path, reverse).to_text(),
    ))
}

/// What staging by entity acts on in one file: an entity, and the change units of it, none
/// standing for all of it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EntityTarget {
    pub path: String,
    pub entity: String,
    pub units: Vec<u32>,
}

/// What the selected `lines` say about the entities they belong to, in the order the diff shows
/// them. Staging by entity stages every entity a line belongs to. Staging `by_unit` stages the
/// units the lines are in; a line in none, such as an entity's header or a line of an entity
/// added whole, stands for the whole entity unless units are selected with it, and context
/// between units stands for nothing.
pub fn entity_targets<'a>(
    lines: impl IntoIterator<Item = &'a DiffLine>,
    by_unit: bool,
) -> Vec<EntityTarget> {
    let mut targets: Vec<(EntityTarget, bool)> = Vec::new();
    for line in lines {
        let Some(entity) = &line.entity else {
            continue;
        };
        let index = match targets
            .iter()
            .position(|(target, _)| target.path == line.path && target.entity == entity.id)
        {
            Some(index) => index,
            None => {
                let target = EntityTarget {
                    path: line.path.clone(),
                    entity: entity.id.clone(),
                    units: Vec::new(),
                };
                targets.push((target, false));
                targets.len() - 1
            }
        };
        let (target, whole) = &mut targets[index];
        match entity.unit {
            _ if !by_unit => *whole = true,
            Some(unit) => target.units.push(unit),
            None if !matches!(line.kind, Kind::Context { .. }) => *whole = true,
            None => {}
        }
    }
    targets
        .into_iter()
        .filter_map(|(mut target, whole)| {
            target.units.sort_unstable();
            target.units.dedup();
            (whole || !target.units.is_empty()).then_some(target)
        })
        .collect()
}

/// Whether `patch` makes every change that `diff`, the file's diff on the same side, makes: the
/// same lines added and removed. Making as many changes is not enough, since a renderer may pair
/// lines differently from git, as a unit wrapping a block around code its neighbour removes does.
/// A patch that unstages, from the staged side's `diff`, is `reversed`.
pub fn makes_every_change(patch: &str, diff: &str, reversed: bool) -> bool {
    let changes = |text: &str, flip: bool| {
        let mut changes: Vec<String> = patch::Patch::parse_text(text)?
            .change_contents()
            .map(|line| match line.split_at_checked(1) {
                Some(("+", rest)) if flip => format!("-{rest}"),
                Some(("-", rest)) if flip => format!("+{rest}"),
                _ => line.to_owned(),
            })
            .collect();
        changes.sort_unstable();
        Some(changes)
    };
    changes(patch, false).is_some_and(|made| Some(made) == changes(diff, reversed))
}

/// The diff lines each row of a rendering shows, 1:1 with `records`, which are each row's OSC
/// 1717 records. A row may show several, as a side-by-side row does with a deletion and the
/// addition replacing it, or none.
///
/// The rendering is read by its records if any row carries a line or span record. A renderer
/// that states its lines lays the diff out as it likes, so its text is no unified diff and must
/// not be parsed as one, not even for rows it says nothing about: such a row may read like a
/// `diff --git` line when the file diffed is itself a diff, and would claim every row below it
/// for a file the diff doesn't have. A rendering without them is read as git's unified diff,
/// from `text`, the rows' text 1:1 with `records`, which is only asked for then.
pub fn diff_lines<R: AsRef<[Record]>>(
    records: &[R],
    text: impl FnOnce() -> Vec<String>,
) -> Vec<Vec<DiffLine>> {
    if states_lines(records) {
        return records
            .iter()
            .map(|row| from_records(row.as_ref()))
            .collect();
    }
    unified::diff_lines(&text())
        .into_iter()
        .map(|line| line.into_iter().collect())
        .collect()
}

fn states_lines<R: AsRef<[Record]>>(records: &[R]) -> bool {
    records.iter().any(|row| {
        row.as_ref()
            .iter()
            .any(|record| matches!(record, Record::Line(_) | Record::Span(_)))
    })
}

/// An entity record names no diff line: it is applied to the row's lines of the same file, and
/// alone makes the row a context row of its unit or entity.
fn from_records(records: &[Record]) -> Vec<DiffLine> {
    let mut lines = Vec::new();
    let mut entity = None;
    for record in records {
        match record {
            Record::Line(line) => lines.extend(from_line_record(line)),
            Record::Span(span) => lines.push(DiffLine {
                path: span.path.clone(),
                kind: Kind::Span {
                    new_lines: span.new_lines.clone(),
                    old_lines: span.old_lines.clone(),
                },
                entity: None,
            }),
            Record::Entity(record) => entity = Some(record),
            Record::Breadcrumb(_) => {}
        }
    }
    let Some(record) = entity else {
        return lines;
    };
    let entity = Entity {
        id: record.id.clone(),
        unit: record.unit,
    };
    if lines.is_empty() {
        return vec![DiffLine {
            path: record.path.clone(),
            kind: Kind::Context { new_line: None },
            entity: Some(entity),
        }];
    }
    for line in lines.iter_mut().filter(|line| line.path == record.path) {
        line.entity = Some(entity.clone());
    }
    lines
}

fn from_line_record(line: &osc1717e::Line) -> Option<DiffLine> {
    let kind = match (line.kind, line.new_line) {
        (LineKind::FileHeader, _) => Kind::FileHeader,
        (LineKind::HunkHeader, Some(new_line)) => Kind::HunkHeader { new_line },
        (LineKind::Context, new_line) => Kind::Context { new_line },
        (LineKind::Added, Some(new_line)) => Kind::Added { new_line },
        // A deletion is told apart from its neighbours by the old file's line; staging one we
        // don't have that for would stage the wrong line.
        (LineKind::Deleted, Some(new_line)) => Kind::Deleted {
            new_line,
            old_line: line.old_line?,
        },
        (_, None) => return None,
    };
    Some(DiffLine {
        path: line.path.clone(),
        kind,
        entity: None,
    })
}

/// Rows of one entity, one after the other, and the row that heads the entity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeadedRows {
    /// The row with the entity's breadcrumb record: the first of `rows`, or one before them if
    /// other entities' rows are between.
    pub heading: usize,
    pub breadcrumb: String,
    /// Those that name no entity, such as one standing for lines left out, are among them if the
    /// rows that do on both sides are.
    pub rows: Range<usize>,
}

/// The rows of each entity that a row heads, by the records of every row, in order.
pub fn headed_rows<'a>(rows: impl IntoIterator<Item = &'a [Record]>) -> Vec<HeadedRows> {
    let mut headings = HashMap::new();
    let mut headed: Vec<HeadedRows> = Vec::new();
    let mut last = None;
    for (index, records) in rows.into_iter().enumerate() {
        let Some(entity) = records.iter().rev().find_map(|record| match record {
            Record::Entity(entity) => Some((&*entity.id, &*entity.path)),
            _ => None,
        }) else {
            continue;
        };
        let breadcrumb = records.iter().find_map(|record| match record {
            Record::Breadcrumb(heading) if (&*heading.id, &*heading.path) == entity => {
                Some(&*heading.breadcrumb)
            }
            _ => None,
        });
        if let Some(breadcrumb) = breadcrumb {
            headings.insert(entity, (index, breadcrumb));
        } else if last == Some(entity)
            && let Some(headed) = headed.last_mut()
        {
            headed.rows.end = index + 1;
            continue;
        }
        last = headings
            .get(&entity)
            .map(|&(heading, breadcrumb): &(usize, &str)| {
                headed.push(HeadedRows {
                    heading,
                    breadcrumb: breadcrumb.to_owned(),
                    rows: index..index + 1,
                });
                entity
            });
    }
    headed
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    fn row(payloads: &[&str]) -> Vec<Record> {
        payloads
            .iter()
            .filter_map(|payload| osc1717e::parse(payload))
            .collect()
    }

    fn line(path: &str, kind: Kind) -> DiffLine {
        DiffLine {
            path: path.to_owned(),
            kind,
            entity: None,
        }
    }

    #[test]
    fn finds_the_line_to_edit_for_a_row() {
        let added = |new_line| line("a", Kind::Added { new_line });
        let deleted = |new_line, old_line| line("a", Kind::Deleted { new_line, old_line });
        let deleted_span = Kind::Span {
            new_lines: None,
            old_lines: Some(5..=6),
        };
        let lines = [
            vec![line("a", Kind::FileHeader)],
            vec![deleted(3, 3), added(3)],
            vec![deleted(3, 4), added(4)],
            vec![deleted(5, 5)],
            vec![line("a", deleted_span.clone())],
            vec![line("a", Kind::Context { new_line: Some(9) })],
            vec![],
            vec![line("b", deleted_span)],
        ];
        let to_edit: Vec<_> = (0..lines.len())
            .map(|row| line_to_edit(&lines, row))
            .collect();
        assert_eq!(
            to_edit,
            [
                Some(("a", None)),
                Some(("a", Some(3))),
                Some(("a", Some(4))),
                Some(("a", Some(5))),
                Some(("a", Some(9))),
                Some(("a", Some(9))),
                None,
                Some(("b", None)),
            ]
        );
    }

    fn in_entity(line: DiffLine, id: &str, unit: Option<u32>) -> DiffLine {
        DiffLine {
            entity: Some(Entity {
                id: id.to_owned(),
                unit,
            }),
            ..line
        }
    }

    fn no_text() -> Vec<String> {
        panic!("a rendering with records is read by them alone")
    }

    #[test]
    fn which_rows_say_what_they_show() {
        let scenarios = [
            (
                "a rendering without records",
                vec![row(&[]), row(&[])],
                false,
            ),
            (
                "a record on any row",
                vec![row(&[]), row(&["1;c;1;;foo.txt"]), row(&[])],
                true,
            ),
            ("a span", vec![row(&["1;e;1-2;;foo.txt"])], true),
            // A renderer announces the protocol with a record naming no line.
            ("the handshake", vec![row(&["1"]), row(&[])], false),
            ("an unknown version", vec![row(&["2;c;1;;foo.txt"])], false),
            // Entity records place a row in a unit but name no line.
            ("only entities", vec![row(&["1;s;1;f;foo.txt"])], false),
            ("an empty rendering", vec![], false),
        ];
        for (name, records, expected) in scenarios {
            assert_eq!(states_lines(&records), expected, "{name}");
        }
    }

    #[test]
    fn a_rendering_with_records_is_read_by_them_alone() {
        // A renderer's picture of a commit adding a test whose input is a diff. The test's
        // `diff --git` line is an added line shown on a row of its own, and the rows between
        // hunks carry no record. Read as a diff, that row would open a section of a file the
        // diff doesn't have and claim every untagged row below it.
        let records = [
            row(&["1;f;;;src/parser.rs"]),
            row(&["1;c;10;;src/parser.rs"]),
            row(&["1;a;11;;src/parser.rs"]),
            row(&["1;a;12;;src/parser.rs"]),
            row(&[]),
            row(&["1;c;40;;src/parser.rs"]),
        ];
        let path = "src/parser.rs";
        assert_eq!(
            diff_lines(&records, no_text),
            [
                vec![line(path, Kind::FileHeader)],
                vec![line(path, Kind::Context { new_line: Some(10) })],
                vec![line(path, Kind::Added { new_line: 11 })],
                vec![line(path, Kind::Added { new_line: 12 })],
                vec![],
                vec![line(path, Kind::Context { new_line: Some(40) })],
            ]
        );
    }

    #[test]
    fn a_row_with_two_records_shows_both_lines() {
        let records = [row(&["1;d;2;2;file1", "1;a;2;;file1"])];
        assert_eq!(
            diff_lines(&records, no_text),
            [vec![
                line(
                    "file1",
                    Kind::Deleted {
                        new_line: 2,
                        old_line: 2
                    }
                ),
                line("file1", Kind::Added { new_line: 2 }),
            ]]
        );
    }

    #[test]
    fn records_naming_no_line() {
        let records = [
            // A file header's line is no line of the file.
            row(&["1;f;10;;foo.txt"]),
            // Without the old file's line a deletion can't be told from its neighbours.
            row(&["1;d;2;;foo.txt"]),
        ];
        assert_eq!(
            diff_lines(&records, no_text),
            [vec![line("foo.txt", Kind::FileHeader)], vec![]]
        );
    }

    #[test]
    fn an_entity_record_is_put_on_the_lines_of_its_row() {
        let add_item = "a.ts::function::addItem";
        let records = [
            row(&["1;s;;a.ts::function::addItem;a.ts", "1;e;3-4;3-4;a.ts"]),
            row(&["1;s;1;a.ts::function::addItem;a.ts", "1;d;3;3;a.ts"]),
            row(&["1;s;1;a.ts::function::addItem;a.ts", "1;a;3;;a.ts"]),
            // A row of a unit showing a line git sees as unchanged.
            row(&["1;s;1;a.ts::function::addItem;a.ts"]),
            // A row standing for a member shown elsewhere.
            row(&["1;s;;a.ts::function::addItem;a.ts"]),
            // An entity of another file names none of the row's lines.
            row(&["1;s;2;b.ts::function::f;b.ts", "1;c;1;;a.ts"]),
        ];
        assert_eq!(
            diff_lines(&records, no_text),
            [
                vec![in_entity(
                    line(
                        "a.ts",
                        Kind::Span {
                            new_lines: Some(3..=4),
                            old_lines: Some(3..=4)
                        }
                    ),
                    add_item,
                    None
                )],
                vec![in_entity(
                    line(
                        "a.ts",
                        Kind::Deleted {
                            new_line: 3,
                            old_line: 3
                        }
                    ),
                    add_item,
                    Some(1)
                )],
                vec![in_entity(
                    line("a.ts", Kind::Added { new_line: 3 }),
                    add_item,
                    Some(1)
                )],
                vec![in_entity(
                    line("a.ts", Kind::Context { new_line: None }),
                    add_item,
                    Some(1)
                )],
                vec![in_entity(
                    line("a.ts", Kind::Context { new_line: None }),
                    add_item,
                    None
                )],
                vec![line("a.ts", Kind::Context { new_line: Some(1) })],
            ]
        );
    }

    #[test]
    fn a_rendering_without_records_is_read_as_a_diff() {
        let text = || {
            [
                "diff --git a/f b/f",
                "--- a/f",
                "+++ b/f",
                "@@ -1 +1 @@",
                "-a",
                "+b",
            ]
            .map(String::from)
            .to_vec()
        };
        let records = vec![row(&["1"]); 6];
        let lines = diff_lines(&records, text);
        assert_eq!(lines[0], [line("f", Kind::FileHeader)]);
        assert_eq!(lines[5], [line("f", Kind::Added { new_line: 1 })]);
    }

    #[test]
    fn places() {
        let place = |kind| line("f", kind).place();
        assert_eq!(
            place(Kind::Added { new_line: 4 }),
            place(Kind::Context { new_line: Some(4) }),
            "an addition that whitespace no longer counts is the same line"
        );
        assert_ne!(
            place(Kind::Deleted {
                new_line: 4,
                old_line: 4
            }),
            place(Kind::Deleted {
                new_line: 4,
                old_line: 5
            }),
            "neighbouring deletions"
        );
        assert_ne!(
            place(Kind::Deleted {
                new_line: 4,
                old_line: 4
            }),
            place(Kind::Added { new_line: 4 }),
        );
        assert_ne!(
            place(Kind::HunkHeader { new_line: 1 }),
            place(Kind::Context { new_line: Some(1) }),
            "a hunk's header and its first line"
        );
        assert_ne!(
            line("f", Kind::FileHeader).place(),
            line("g", Kind::FileHeader).place()
        );
        assert_ne!(
            place(Kind::Span {
                new_lines: Some(4..=7),
                old_lines: Some(4..=5)
            }),
            place(Kind::Span {
                new_lines: Some(4..=4),
                old_lines: Some(4..=4)
            }),
            "an entity's header and the unit opening it"
        );
        let span = |unit| DiffLine {
            entity: Some(Entity {
                id: "f::fn::a".into(),
                unit,
            }),
            ..line(
                "f",
                Kind::Span {
                    new_lines: Some(4..=4),
                    old_lines: Some(4..=4),
                },
            )
        };
        assert_ne!(
            span(None).place(),
            span(Some(1)).place(),
            "an entity's header and its only unit, of the same line"
        );
        assert_eq!(
            span(Some(1)).place(),
            span(Some(2)).place(),
            "a unit numbered anew once one before it is staged"
        );
        assert_ne!(
            place(Kind::Span {
                new_lines: Some(3..=4),
                old_lines: Some(3..=4)
            }),
            place(Kind::Added { new_line: 3 }),
            "a span and the first line it stands for"
        );
        assert_eq!(place(Kind::Context { new_line: None }), None);
        assert_eq!(place(Kind::NoNewline), None);
    }

    #[test]
    fn a_span_covers_the_places_of_its_lines() {
        let covered = |kind| line("f", kind).covered_places();
        let deleted = |old_line| {
            place_of(Kind::Deleted {
                new_line: 3,
                old_line,
            })
        };
        assert_eq!(
            covered(Kind::Span {
                new_lines: Some(3..=4),
                old_lines: Some(3..=3)
            }),
            [
                place_of(Kind::Added { new_line: 3 }),
                place_of(Kind::Added { new_line: 4 }),
                deleted(3),
            ]
        );
        assert_eq!(covered(Kind::Added { new_line: 3 }), []);
    }

    fn place_of(kind: Kind) -> Place {
        line("f", kind).place().expect("a line with a place")
    }

    #[test]
    fn rows_under_each_entitys_heading() {
        let entity = |id: &str| format!("1;s;1;{id};a.ts");
        let heading = |id: &str, name: &str| {
            row(&[
                &format!("1;s;;{id};a.ts"),
                &format!("1;b;{id};{name};a.ts"),
                "1;e;3-4;3-4;a.ts",
            ])
        };
        let records = [
            row(&["1;f;;;a.ts"]),
            heading("add", "Cart %E2%80%BA add"),
            row(&[]),
            row(&[&entity("add"), "1;d;3;3;a.ts"]),
            row(&[]),
            heading("total", "total"),
            row(&[&entity("total"), "1;a;4;;a.ts"]),
            row(&[&entity("add"), "1;a;5;;a.ts"]),
            // The same id in another file, whose heading isn't there.
            row(&["1;s;;add;b.ts", "1;c;9;9;b.ts"]),
            row(&["1;s;;add;b.ts", "1;c;10;10;b.ts"]),
        ];
        let headed = |heading, breadcrumb: &str, rows| HeadedRows {
            heading,
            breadcrumb: breadcrumb.to_owned(),
            rows,
        };
        assert_eq!(
            headed_rows(records.iter().map(Vec::as_slice)),
            [
                headed(1, "Cart › add", 1..4),
                headed(5, "total", 5..7),
                headed(1, "Cart › add", 7..8),
            ]
        );
    }

    #[test]
    fn a_span_stands_for_every_change_line_in_it() {
        let span = line(
            "f",
            Kind::Span {
                new_lines: Some(3..=4),
                old_lines: Some(3..=3),
            },
        );
        let change = |line, deleted| ChangeLine { line, deleted };
        assert_eq!(
            span.change_lines(),
            [change(3, false), change(4, false), change(3, true)]
        );
        assert_eq!(
            line("f", Kind::Context { new_line: Some(3) }).change_lines(),
            []
        );
    }

    #[test]
    fn copies_lines_as_they_are_in_the_file_or_as_a_patch() {
        let diff = "\
diff --git a/f b/f
--- a/f
+++ b/f
@@ -1,3 +1,3 @@
 a
-b
+B
 c
@@ -8 +8,2 @@
 h
+i
";
        let lines = |changes: &[(u32, bool)], context: &[u32]| FileLines {
            path: "f".into(),
            changes: (changes.iter())
                .map(|&(line, deleted)| ChangeLine { line, deleted })
                .collect(),
            context: context.to_vec(),
        };
        let copy = |files: &[&FileLines], as_patch| {
            let files: Vec<_> = files.iter().map(|&file| (file, diff.to_owned())).collect();
            text_to_copy(&files, as_patch)
        };
        let added = lines(&[(2, false)], &[3]);
        assert_eq!(copy(&[&added], false), Some("B\nc\n".into()));
        let both = lines(&[(2, false), (2, true)], &[]);
        assert_eq!(copy(&[&both], false), Some("-b\n+B\n".into()));

        let header = "diff --git a/f b/f\n--- a/f\n+++ b/f\n";
        let patch = format!("{header}@@ -3,1 +2,2 @@\n+B\n c\n");
        assert_eq!(copy(&[&added], true), Some(patch.clone()));
        assert_eq!(
            copy(&[&added, &added], false),
            Some(patch.repeat(2)),
            "to tell the files apart"
        );
        let apart = lines(&[(2, false), (9, false)], &[]);
        assert_eq!(
            copy(&[&apart], false),
            Some(format!("{header}@@ -2,0 +2 @@\n+B\n@@ -8,0 +9 @@\n+i\n"))
        );
        assert_eq!(copy(&[&lines(&[(5, false)], &[])], false), None);
        assert_eq!(copy(&[&lines(&[], &[])], false), Some(String::new()));
    }

    #[test]
    fn stages_lines_or_the_whole_file() {
        let diff = "\
diff --git a/f b/f
--- a/f
+++ b/f
@@ -1,2 +1,2 @@
 a
-b
+B
";
        let added = ChangeLine {
            line: 2,
            deleted: false,
        };
        let deleted = ChangeLine {
            line: 2,
            deleted: true,
        };
        assert_eq!(
            staging(diff, &[added], "f", false),
            Some(Staging::Lines(
                "--- a/f\n+++ b/f\n@@ -1,2 +1,3 @@\n a\n+B\n b\n".into()
            ))
        );
        assert_eq!(
            staging(diff, &[added, deleted], "f", false),
            Some(Staging::WholeFile)
        );
        let elsewhere = ChangeLine {
            line: 9,
            deleted: false,
        };
        assert_eq!(staging(diff, &[elsewhere], "f", false), None);
    }

    #[test]
    fn a_patch_making_every_change_of_the_file() {
        let diff = "diff --git a/w.ts b/w.ts\n--- a/w.ts\n+++ b/w.ts\n@@ -1,6 +1,8 @@\n \
                    export function a() {\n-  if (Cart) {\n-  }\n   if (item) {\n+    if (Cart) {\n\
                    +    }\n+    if (item) {\n+    }\n   }\n }\n";
        // As many changes, but not the same ones.
        let unit = "diff --git a/w.ts b/w.ts\n--- a/w.ts\n+++ b/w.ts\n@@ -1,4 +1,8 @@\n \
                    export function a() {\n-  if (Cart) {\n-  }\n+  if (item) {\n+    if (Cart) {\n\
                    +    }\n+    if (item) {\n+    }\n+  }\n   if (item) {\n";
        assert!(makes_every_change(diff, diff, false));
        assert!(!makes_every_change(unit, diff, false));
        let reversed = "--- a/w.ts\n+++ b/w.ts\n@@ -1,8 +1,6 @@\n export function a() {\n\
                        +  if (Cart) {\n+  }\n   if (item) {\n-    if (Cart) {\n-    }\n-    if (item) {\n\
                        -    }\n   }\n }\n";
        assert!(
            makes_every_change(reversed, diff, true),
            "unstaging, by a reversed patch"
        );
        assert!(!makes_every_change(reversed, diff, false));
    }

    #[test]
    fn entity_targets_of_a_selection() {
        let add = "a.ts::function::add";
        let sub = "a.ts::function::sub";
        let row = |id: &str, unit, kind| in_entity(line("a.ts", kind), id, unit);
        let span = Kind::Span {
            new_lines: Some(1..=2),
            old_lines: None,
        };
        let added = Kind::Added { new_line: 3 };
        let deleted = Kind::Deleted {
            new_line: 3,
            old_line: 3,
        };
        let context = Kind::Context { new_line: None };
        let target = |entity: &str, units: &[u32]| EntityTarget {
            path: "a.ts".into(),
            entity: entity.into(),
            units: units.to_vec(),
        };
        let scenarios = [
            (
                "lines that say nothing about an entity are left out",
                vec![line("a.ts", added.clone())],
                false,
                vec![],
            ),
            (
                "an entity once, however many of its lines are selected",
                vec![
                    row(add, None, span.clone()),
                    row(add, Some(1), deleted.clone()),
                    row(add, Some(2), added.clone()),
                    row(sub, None, span.clone()),
                ],
                false,
                vec![target(add, &[]), target(sub, &[])],
            ),
            (
                "a unit's line stands for its unit",
                vec![row(add, Some(2), added.clone())],
                true,
                vec![target(add, &[2])],
            ),
            (
                "units are collected, once each and in order",
                vec![
                    row(add, Some(3), added.clone()),
                    row(add, Some(1), deleted.clone()),
                    row(add, Some(1), added.clone()),
                ],
                true,
                vec![target(add, &[1, 3])],
            ),
            (
                "a header stands for the whole entity",
                vec![row(add, None, span.clone())],
                true,
                vec![target(add, &[])],
            ),
            (
                "a line of an added entity, which has no units, stands for the whole entity",
                vec![row(add, None, added.clone())],
                true,
                vec![target(add, &[])],
            ),
            (
                "a header selected along with units adds nothing to them",
                vec![
                    row(add, None, span.clone()),
                    row(add, Some(2), added.clone()),
                ],
                true,
                vec![target(add, &[2])],
            ),
            (
                "context between units stands for nothing",
                vec![row(add, None, context.clone())],
                true,
                vec![],
            ),
            (
                "context between units is still part of the entity",
                vec![row(add, None, context.clone())],
                false,
                vec![target(add, &[])],
            ),
        ];
        for (name, lines, by_unit, expected) in scenarios {
            assert_eq!(entity_targets(&lines, by_unit), expected, "{name}");
        }
    }
}

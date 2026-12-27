//! A diff as far as a frontend has read it, and what its rows are to comment on.

use std::cell::OnceCell;
use std::ops::RangeInclusive;
use std::sync::Arc;

use poorgit_diff::{DiffLine, FileLines};
use poorgit_git::File;
use poorgit_renderer::Update;
use poorgit_term::Row;

use crate::{DiffRequest, DiffSelection, PaneFile, Source};

/// The diff lines that each of `rows`, all those of a rendering so far, shows.
pub fn diff_lines(rows: &[Row]) -> Vec<Vec<DiffLine>> {
    let records: Vec<_> = rows.iter().map(|row| &row.records).collect();
    poorgit_diff::diff_lines(&records, || {
        rows.iter()
            .map(|row| row.text.trim_end().to_owned())
            .collect()
    })
}

#[derive(Debug)]
pub struct ShownDiff {
    pub request: DiffRequest,
    /// What it is of to the user, such as `pull request #7`, where it isn't of one commit or the
    /// working tree.
    pub name: Option<String>,
    rows: Vec<Row>,
    /// Read from `rows` once they are asked for: a long diff takes a while to read, and each part
    /// of it that arrives can change what the rows before it show.
    lines: OnceCell<Arc<[Vec<DiffLine>]>>,
}

impl ShownDiff {
    pub fn new(request: DiffRequest, name: Option<String>) -> Self {
        Self {
            request,
            name,
            rows: Vec::new(),
            lines: OnceCell::new(),
        }
    }

    /// Takes `rows` in place of those from `from` on, as a renderer may go back over some it has
    /// printed.
    pub fn read(&mut self, from: usize, rows: impl IntoIterator<Item = Row>) {
        self.rows.truncate(from);
        self.rows.extend(rows);
        self.lines.take();
    }

    /// Takes an update's rows, and gives the first row that it changes: what an earlier row shows
    /// can depend on those after it.
    pub fn update(&mut self, update: &Update) -> usize {
        let before = self.lines().clone();
        self.read(update.from, update.rows.iter().cloned());
        let changed = before
            .iter()
            .zip(self.lines().iter())
            .position(|(old, new)| old != new);
        changed.map_or(update.from, |row| row.min(update.from))
    }

    pub fn rows(&self) -> &[Row] {
        &self.rows
    }

    pub fn rows_mut(&mut self) -> &mut [Row] {
        self.lines.take();
        &mut self.rows
    }

    /// The diff lines each row shows.
    pub fn lines(&self) -> &Arc<[Vec<DiffLine>]> {
        self.lines.get_or_init(|| diff_lines(&self.rows).into())
    }

    pub fn lines_of(&self, rows: RangeInclusive<usize>) -> Vec<&DiffLine> {
        rows.filter_map(|row| self.lines().get(row))
            .flatten()
            .collect()
    }

    /// `lines` of it as a selection, `files` being the working tree's.
    pub fn selection(
        &self,
        lines: Vec<FileLines>,
        files: &[File],
    ) -> Result<DiffSelection, String> {
        match &self.request.source {
            Source::Side(side) => {
                let changes = lines.into_iter().map(|lines| {
                    let file = PaneFile::find(files, *side, &lines.path)?;
                    Ok((file, lines))
                });
                Ok(DiffSelection::Changes(
                    changes.collect::<Result<_, String>>()?,
                ))
            }
            Source::CommitFile { hash, .. } => Ok(DiffSelection::Commit {
                hash: hash.clone(),
                files: lines,
            }),
            Source::CommitRange { parent, last, .. } => Ok(DiffSelection::Range {
                name: self.name.clone(),
                base: parent.clone(),
                last: last.clone(),
                files: lines,
            }),
            Source::Commit(_)
            | Source::Log { .. }
            | Source::AllBranchesLog(_)
            | Source::Stash(_) => Err("The lines of this diff can't be read again".into()),
        }
    }

    /// The diff lines that rows `first..=last` stand for, stepping past a trailing hunk header so
    /// the comment anchors to the hunk's first line.
    #[cfg(feature = "agents")]
    pub fn comment_lines(&self, first: usize, mut last: usize) -> Vec<FileLines> {
        if let Some([line, ..]) = self.lines().get(last).map(Vec::as_slice)
            && matches!(line.kind, poorgit_diff::Kind::HunkHeader { .. })
        {
            last += 1;
        }
        FileLines::of(self.lines_of(first..=last))
    }

    /// What a comment for an agent on `lines` of it is on, `files` being the working tree's.
    #[cfg(feature = "agents")]
    pub fn comment_on(
        &self,
        lines: Vec<FileLines>,
        files: &[File],
    ) -> Result<DiffSelection, String> {
        if lines.is_empty() {
            return Err("There are no lines of a file to comment on".into());
        }
        match (&self.request.source, &self.name) {
            (Source::CommitRange { .. }, None) => {
                Err("Can't comment on the diff of several commits".into())
            }
            (
                Source::Commit(_)
                | Source::Log { .. }
                | Source::AllBranchesLog(_)
                | Source::Stash(_),
                _,
            ) => Err("There is nothing to comment on in this diff".into()),
            _ => self.selection(lines, files),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use poorgit_git::bstr::BString;

    use super::*;
    use crate::DiffSettings;

    #[test]
    fn says_an_earlier_row_changed_once_later_ones_show_what_it_is() {
        let request = DiffRequest {
            path: BString::default(),
            paths: Arc::from([]),
            source: Source::Side(poorgit_git::DiffSide::Unstaged),
            renderer: None,
            columns: 80,
            rows: 40,
            settings: DiffSettings::default(),
            in_order: false,
            generated: crate::GeneratedFiles::Show,
            version: None,
        };
        let mut diff = ShownDiff::new(request, None);
        let mut read = |from, rows: &[&str], done| {
            let update = Update {
                from,
                rows: rows.iter().map(|&row| row.into()).collect(),
                images: Vec::new(),
                done,
            };
            diff.update(&update)
        };
        let header = [
            "diff --git a/a b/a",
            "--- a/a",
            "+++ b/a",
            "@@ -1,2 +1,3 @@",
        ];
        assert_eq!(read(0, &header, false), 0);
        // An unchanged line that is blank, which could also be the end of the diff.
        assert_eq!(read(4, &[" "], false), 4);
        assert_eq!(read(5, &["+two", " three"], true), 4);
        assert_eq!(diff.lines_of(4..=4).len(), 1);
    }
}

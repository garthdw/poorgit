//! Which rows of a rendering are which of an earlier one's, by their text, for a diff whose files
//! have changed since: lines added above a line give it another number.

use std::ops::Range;

use imara_diff::{Algorithm, Diff, InternedInput};

/// A row of a rendering, to find it by in another.
#[derive(Clone, Debug)]
pub struct AlignedRow<'a> {
    pub text: &'a str,
    /// Those of the lines it shows, which may be printed beside them.
    pub numbers: Vec<u32>,
    /// Whether the renderer may have printed line numbers beside the line, which git doesn't.
    pub has_gutter: bool,
}

/// Rows in a row that both renderings have.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Run {
    pub before: Range<usize>,
    after: usize,
}

impl Run {
    pub fn row_after(&self, before: usize) -> usize {
        self.after + before - self.before.start
    }
}

/// The rows that two renderings share, in order.
#[derive(Clone, Debug)]
pub struct Alignment(Vec<Run>);

impl Alignment {
    pub fn new<'a>(
        before: impl Iterator<Item = AlignedRow<'a>>,
        after: impl Iterator<Item = AlignedRow<'a>>,
    ) -> Self {
        let mut input = InternedInput::default();
        input.update_before(before.map(text_without_numbers));
        input.update_after(after.map(text_without_numbers));
        let diff = Diff::compute(Algorithm::Histogram, &input);
        let mut runs = Vec::new();
        let (mut before, mut after) = (0, 0);
        let end = input.before.len();
        let changes = diff
            .hunks()
            .map(|hunk| (to_usize(hunk.before), to_usize(hunk.after).end));
        for (changed, after_end) in changes.chain([(end..end, 0)]) {
            if before < changed.start {
                runs.push(Run {
                    before: before..changed.start,
                    after,
                });
            }
            (before, after) = (changed.end, after_end);
        }
        Self(runs)
    }

    /// The row nearest `row` that is still there, at or below it first on ties, and where it is now.
    pub fn nearest(&self, row: usize) -> Option<(usize, usize)> {
        self.0
            .iter()
            .map(|run| (row.clamp(run.before.start, run.before.end - 1), run))
            .min_by_key(|(kept, _)| (kept.abs_diff(row), *kept < row))
            .map(|(kept, run)| (kept, run.row_after(kept)))
    }

    /// The rows around `before` that are still there with it, if it is.
    pub fn run_of(&self, before: usize) -> Option<&Run> {
        let index = self.0.partition_point(|run| run.before.end <= before);
        self.0.get(index).filter(|run| run.before.contains(&before))
    }
}

fn to_usize(range: Range<u32>) -> Range<usize> {
    range.start as usize..range.end as usize
}

/// The row's text without the line numbers beside it or how they are padded. Numbers before any
/// letter are taken for some, and so are those of the lines the row shows, wherever they are: side
/// by side, the new file's are in the middle.
fn text_without_numbers(row: AlignedRow) -> String {
    if !row.has_gutter {
        return row.text.to_owned();
    }
    let mut kept = String::with_capacity(row.text.len());
    let mut seen_letter = false;
    let mut rest = row.text;
    while let Some(first) = rest.chars().next() {
        let digits = rest.len() - rest.trim_start_matches(|c: char| c.is_ascii_digit()).len();
        let (token, after) = rest.split_at(digits.max(first.len_utf8()));
        rest = after;
        if digits > 0 {
            let is_in_word = kept.ends_with(char::is_alphanumeric)
                || rest.starts_with(|c: char| c.is_alphabetic() || c == '_');
            let is_line_number = !seen_letter
                || token
                    .parse()
                    .is_ok_and(|number| row.numbers.contains(&number));
            if is_line_number && !is_in_word {
                continue;
            }
        }
        seen_letter |= first.is_alphabetic();
        if !first.is_whitespace() {
            kept.push_str(token);
        }
    }
    kept
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plain(text: &str) -> AlignedRow<'_> {
        AlignedRow {
            text,
            numbers: Vec::new(),
            has_gutter: false,
        }
    }

    fn row_after(before: &[&str], after: &[&str], row: usize) -> Option<usize> {
        let rows = |texts: &'static [&'static str]| texts.iter().map(|text| plain(text));
        let leak = |texts: &[&str]| -> &'static [&'static str] {
            let texts: Vec<&'static str> = texts
                .iter()
                .map(|text| &*Box::leak(text.to_string().into_boxed_str()))
                .collect();
            Box::leak(texts.into_boxed_slice())
        };
        let alignment = Alignment::new(rows(leak(before)), rows(leak(after)));
        Some(alignment.run_of(row)?.row_after(row))
    }

    #[test]
    fn finds_rows_moved_by_others() {
        let before = ["a", "b", "}", "c", "d", "}"];
        let after = ["new", "a", "b", "}", "changed", "d", "}"];
        let found: Vec<_> = (0..before.len())
            .map(|row| row_after(&before, &after, row))
            .collect();
        assert_eq!(found, [Some(1), Some(2), Some(3), None, Some(5), Some(6)]);
    }

    #[test]
    fn finds_the_nearest_row_left() {
        let rows = |texts: [&'static str; 5]| texts.into_iter().map(plain);
        let alignment = Alignment::new(
            rows(["a", "b", "c", "d", "e"]),
            rows(["new", "a", "x", "y", "e"]),
        );
        assert_eq!(alignment.nearest(1), Some((0, 1)));
        assert_eq!(alignment.nearest(2), Some((4, 4)), "below on a tie");
        assert_eq!(alignment.nearest(4), Some((4, 4)));
    }

    #[test]
    fn leaves_out_the_line_numbers_beside_a_line() {
        let text = |text, number| {
            text_without_numbers(AlignedRow {
                text,
                numbers: vec![number],
                has_gutter: true,
            })
        };
        assert_eq!(
            text("    ⋮  9 │let x9 = 5;", 9),
            text("    ⋮ 12 │let x9 = 5;", 12)
        );
        assert_eq!(text(" 3 │old │  9 │new", 9), text(" 3 │old │ 12 │new", 12));
        assert_ne!(text(" 9 │let x = 5;", 9), text(" 9 │let x = 6;", 9));
    }
}

//! A unified diff of one file, as git prints it, and the patches built from some of its lines.

use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

use regex::Regex;

/// Captures, in order: the old start, the old length (omitted by git when it is 1), the new
/// start, the new length (likewise), and what follows the header.
static HUNK_HEADER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^@@ -(\d+)(?:,(\d+))? \+(\d+)(?:,(\d+))? @@(.*)$").expect("the pattern is valid")
});

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Patch {
    /// The lines above the first hunk, such as `diff --git` and `+++ b/file`.
    header: Vec<String>,
    hunks: Vec<Hunk>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Hunk {
    old_start: u32,
    new_start: u32,
    /// The lengths the header line declares, which a faithful body matches.
    declared_old_len: u32,
    declared_new_len: u32,
    /// What follows the header's `@@`, such as the function the hunk is in.
    context: String,
    body: Vec<PatchLine>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct PatchLine {
    kind: LineKind,
    /// The whole line, its `+`, `-` or space included.
    content: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LineKind {
    Header,
    HunkHeader,
    Added,
    Deleted,
    Context,
    /// `\ No newline at end of file`
    NoNewline,
}

/// A line of a patch, with the new and old file's lines it is at. A hunk header is at its
/// hunk's first line, a header line at line 1, and a deletion at the new file's line it sits
/// before.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NumberedLine {
    pub kind: LineKind,
    pub new_line: u32,
    pub old_line: u32,
}

/// A change line of a file's diff, as a patch of it is built and read: an addition by its line
/// in the new file, a deletion by its line in the old one, since consecutive deletions share
/// their place in the new file.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ChangeLine {
    pub line: u32,
    pub deleted: bool,
}

impl Patch {
    /// Parses a file's diff given as its lines. `None` when a line starting with `@@` is no hunk
    /// header.
    pub fn parse<S: AsRef<str>>(lines: &[S]) -> Option<Self> {
        let mut header = Vec::new();
        let mut hunks: Vec<Hunk> = Vec::new();
        for line in lines {
            let line = line.as_ref();
            if line.starts_with("@@") {
                hunks.push(Hunk::parse_header(line)?);
            } else if let Some(hunk) = hunks.last_mut() {
                hunk.body.push(PatchLine {
                    kind: body_line_kind(line),
                    content: line.to_owned(),
                });
            } else {
                header.push(line.to_owned());
            }
        }
        Some(Self { header, hunks })
    }

    /// [`Self::parse`] for the diff as git prints it. Unlike `str::lines`, this keeps the
    /// carriage return a line of a file may end in, without which git can't apply the patch.
    pub fn parse_text(diff: &str) -> Option<Self> {
        Self::parse(&diff.split_terminator('\n').collect::<Vec<_>>())
    }

    /// Whether every hunk's body matches the lengths its header declares. A faithful unified
    /// diff always does; a rendering that restructured the body doesn't. A renderer that puts
    /// line numbers in a gutter shifts the `+`/`-` off the start of each line, so every line
    /// reads as context and the lengths no longer match. So this tells whether a rendered diff
    /// can be read as a unified diff at all, rather than trusting a mis-parse.
    pub fn is_well_formed(&self) -> bool {
        self.hunks.iter().all(Hunk::matches_header)
    }

    /// [`Self::is_well_formed`] for a diff we have only the beginning of, whose last hunk may not
    /// have arrived whole: that one only has to fit within what its header declares. A
    /// restructured rendering still fails, since reading a change as context counts it on both
    /// sides, making the hunk longer than declared rather than shorter.
    pub fn is_well_formed_so_far(&self) -> bool {
        let Some((last, rest)) = self.hunks.split_last() else {
            return true;
        };
        rest.iter().all(Hunk::matches_header)
            && last.len(LineKind::Deleted) <= last.declared_old_len
            && last.len(LineKind::Added) <= last.declared_new_len
    }

    /// Every line of the patch, in order, with where it is in the new and old file.
    pub fn numbered_lines(&self) -> Vec<NumberedLine> {
        let header = NumberedLine {
            kind: LineKind::Header,
            new_line: 1,
            old_line: 1,
        };
        let mut lines = vec![header; self.header.len()];
        for hunk in &self.hunks {
            let (mut new_line, mut old_line) = (hunk.new_start, hunk.old_start);
            lines.push(NumberedLine {
                kind: LineKind::HunkHeader,
                new_line,
                old_line,
            });
            for line in &hunk.body {
                lines.push(NumberedLine {
                    kind: line.kind,
                    new_line,
                    old_line,
                });
                if matches!(line.kind, LineKind::Added | LineKind::Context) {
                    new_line += 1;
                }
                if matches!(line.kind, LineKind::Deleted | LineKind::Context) {
                    old_line += 1;
                }
            }
        }
        lines
    }

    /// See [`crate::line_after`].
    pub fn line_after(&self, line: u32) -> u32 {
        let mut after = line;
        for hunk in self.hunks.iter().take_while(|hunk| hunk.old_start < line) {
            if hunk.old_start + hunk.declared_old_len > line {
                return hunk.new_start;
            }
            after = after + hunk.declared_new_len - hunk.declared_old_len;
        }
        after
    }

    /// The indices, among [`Self::numbered_lines`], of the change lines given, each once. A line
    /// the diff has no change for contributes nothing.
    pub fn change_line_indices(&self, lines: &[ChangeLine]) -> Vec<usize> {
        let by_line: HashMap<ChangeLine, usize> = self.changes().collect();
        let mut seen = HashSet::new();
        lines
            .iter()
            .filter_map(|line| by_line.get(line).copied())
            .filter(|&index| seen.insert(index))
            .collect()
    }

    /// The change lines' contents, `+` or `-` included.
    pub fn change_contents(&self) -> impl Iterator<Item = &str> {
        self.hunks
            .iter()
            .flat_map(|hunk| &hunk.body)
            .filter(|line| line.is_change())
            .map(|line| line.content.as_str())
    }

    /// Every change line of the diff.
    pub fn change_lines(&self) -> impl Iterator<Item = ChangeLine> {
        self.changes().map(|(line, _)| line)
    }

    pub fn is_empty(&self) -> bool {
        self.hunks.is_empty()
    }

    /// How many change lines the diff has.
    pub fn change_count(&self) -> usize {
        self.changes().count()
    }

    fn changes(&self) -> impl Iterator<Item = (ChangeLine, usize)> {
        self.numbered_lines()
            .into_iter()
            .enumerate()
            .filter_map(|(index, line)| match line.kind {
                LineKind::Added => Some((
                    ChangeLine {
                        line: line.new_line,
                        deleted: false,
                    },
                    index,
                )),
                LineKind::Deleted => Some((
                    ChangeLine {
                        line: line.old_line,
                        deleted: true,
                    },
                    index,
                )),
                _ => None,
            })
    }

    /// The patch of the `included` lines alone, by their indices among
    /// [`Self::numbered_lines`], of the file at `path`, to apply as it is or, if `reverse`, with
    /// `git apply --reverse`.
    ///
    /// Lines left out turn into what the file they are applied to has: a deletion into context
    /// and an addition into nothing, or the other way round in reverse. Its header names the
    /// file on both sides rather than the diff's own, which would confuse git about a new or
    /// deleted file.
    pub fn select(&self, included: &[usize], path: &str, reverse: bool) -> Self {
        let included: HashSet<usize> = included.iter().copied().collect();
        let mut hunks = Vec::new();
        let mut offset: i64 = 0;
        let mut first_index = self.header.len();
        for hunk in &self.hunks {
            let mut selected = Hunk {
                old_start: hunk.old_start,
                new_start: 0,
                declared_old_len: 0,
                declared_new_len: 0,
                context: hunk.context.clone(),
                body: hunk.select(first_index + 1, &included, reverse),
            };
            first_index += hunk.body.len() + 1;
            let old_len = i64::from(selected.len(LineKind::Deleted));
            let new_len = i64::from(selected.len(LineKind::Added));
            // A hunk of a side that is empty starts a line before the first line of the side.
            let empty_side = if old_len == 0 {
                1
            } else if new_len == 0 {
                -1
            } else {
                0
            };
            let new_start = i64::from(hunk.old_start) + offset + empty_side;
            selected.new_start = u32::try_from(new_start).unwrap_or(0);
            offset += new_len - old_len;
            if selected.body.iter().any(PatchLine::is_change) {
                hunks.push(selected);
            }
        }
        Self {
            header: vec![format!("--- a/{path}"), format!("+++ b/{path}")],
            hunks,
        }
    }

    /// The lines of each hunk from the first to the last that is `wanted`, to read rather than to
    /// apply.
    pub fn excerpt(&self, wanted: impl Fn(&NumberedLine) -> bool) -> Self {
        let numbered = self.numbered_lines();
        let mut first_index = self.header.len();
        let mut hunks = Vec::new();
        for hunk in &self.hunks {
            let body = first_index + 1..first_index + 1 + hunk.body.len();
            first_index = body.end;
            let lines: Vec<(&NumberedLine, &PatchLine)> =
                numbered[body].iter().zip(&hunk.body).collect();
            let is_wanted = |(line, _): &(&NumberedLine, &PatchLine)| wanted(line);
            let (Some(first), Some(last)) = (
                lines.iter().position(is_wanted),
                lines.iter().rposition(is_wanted),
            ) else {
                continue;
            };
            let mut excerpt = Hunk {
                old_start: lines[first].0.old_line,
                new_start: lines[first].0.new_line,
                body: lines[first..=last]
                    .iter()
                    .map(|(_, line)| (*line).clone())
                    .collect(),
                ..hunk.clone()
            };
            // git numbers a side without lines by the line before it, as `hunk` already does if it
            // has none there either.
            if excerpt.len(LineKind::Deleted) == 0 && hunk.declared_old_len > 0 {
                excerpt.old_start = excerpt.old_start.saturating_sub(1);
            }
            if excerpt.len(LineKind::Added) == 0 && hunk.declared_new_len > 0 {
                excerpt.new_start = excerpt.new_start.saturating_sub(1);
            }
            hunks.push(excerpt);
        }
        Self {
            header: Vec::new(),
            hunks,
        }
    }

    /// [`Self::excerpt`] under the diff's own header.
    pub fn excerpt_with_header(&self, wanted: impl Fn(&NumberedLine) -> bool) -> Self {
        Self {
            header: self.header.clone(),
            ..self.excerpt(wanted)
        }
    }

    /// The lines of its only hunk as they are in the file, without the `+`, `-` or space each
    /// starts with, unless that tells some apart. `None` for more hunks.
    pub fn to_plain_text(&self) -> Option<String> {
        let [hunk] = self.hunks.as_slice() else {
            return None;
        };
        let has = |kind| hunk.body.iter().any(|line| line.kind == kind);
        let keeps_signs =
            has(LineKind::NoNewline) || has(LineKind::Added) && has(LineKind::Deleted);
        let lines = hunk.body.iter().map(|line| {
            let content = line.content.as_str();
            let text = if keeps_signs {
                content
            } else {
                content.get(1..).unwrap_or_default()
            };
            format!("{text}\n")
        });
        Some(lines.collect())
    }

    /// The patch as `git apply` reads it, or nothing when it changes nothing.
    pub fn to_text(&self) -> String {
        if self.hunks.is_empty() {
            return String::new();
        }
        let mut text = String::new();
        for line in &self.header {
            text.push_str(line);
            text.push('\n');
        }
        for hunk in &self.hunks {
            let (old_len, new_len) = (hunk.len(LineKind::Deleted), hunk.len(LineKind::Added));
            // git leaves out a length of 1, but always gives the old one.
            let new_len = if new_len == 1 {
                String::new()
            } else {
                format!(",{new_len}")
            };
            text.push_str(&format!(
                "@@ -{},{old_len} +{}{new_len} @@{}\n",
                hunk.old_start, hunk.new_start, hunk.context
            ));
            for line in &hunk.body {
                text.push_str(&line.content);
                text.push('\n');
            }
        }
        text
    }
}

impl Hunk {
    fn parse_header(line: &str) -> Option<Self> {
        let captures = HUNK_HEADER.captures(line)?;
        let number = |group| captures.get(group).map(|m| m.as_str().parse()).transpose();
        Some(Self {
            old_start: number(1).ok()??,
            declared_old_len: number(2).ok()?.unwrap_or(1),
            new_start: number(3).ok()??,
            declared_new_len: number(4).ok()?.unwrap_or(1),
            context: captures.get(5).map_or("", |m| m.as_str()).to_owned(),
            body: Vec::new(),
        })
    }

    /// The hunk's length in the old file, counting its deletions, or in the new file, counting
    /// its additions; context counts towards both.
    fn len(&self, change: LineKind) -> u32 {
        let count = self
            .body
            .iter()
            .filter(|line| line.kind == change || line.kind == LineKind::Context)
            .count();
        u32::try_from(count).unwrap_or(u32::MAX)
    }

    fn matches_header(&self) -> bool {
        self.len(LineKind::Deleted) == self.declared_old_len
            && self.len(LineKind::Added) == self.declared_new_len
    }

    /// The body with only the `included` lines changing, the body's first line being at
    /// `first_index`. See [`Patch::select`].
    fn select(
        &self,
        first_index: usize,
        included: &HashSet<usize>,
        reverse: bool,
    ) -> Vec<PatchLine> {
        let mut body = Vec::new();
        // The lines of the file being changed that are left out become context, but wait here
        // until the selected additions of their block are out: [selected deletions] [selected
        // additions] [left-out deletions], so that an addition replaces the deletion before it.
        // An addition coming after left-out additions of its block goes after the context
        // instead, unless a selected deletion came first: they are then a pair, such as a span's
        // deletion and addition, and the addition follows the deletion it replaces.
        let mut pending: Vec<PatchLine> = Vec::new();
        let mut left_out_addition = false;
        let mut selected_deletion = false;
        let mut skipped_no_newline = None;
        for (offset, line) in self.body.iter().enumerate() {
            let index = first_index + offset;
            if line.content.is_empty() {
                break;
            }
            match line.kind {
                LineKind::Context => {
                    body.append(&mut pending);
                    left_out_addition = false;
                    selected_deletion = false;
                    body.push(line.clone());
                    continue;
                }
                LineKind::NoNewline => {
                    if skipped_no_newline != Some(index) {
                        body.append(&mut pending);
                        body.push(line.clone());
                    }
                    continue;
                }
                _ => {}
            }
            let of_the_file = (line.kind == LineKind::Deleted) != reverse;
            if included.contains(&index) {
                if of_the_file || (left_out_addition && !selected_deletion) {
                    body.append(&mut pending);
                }
                selected_deletion |= of_the_file;
                body.push(line.clone());
            } else if of_the_file {
                pending.push(PatchLine {
                    kind: LineKind::Context,
                    content: format!(" {}", line.content.get(1..).unwrap_or_default()),
                });
            } else {
                left_out_addition = true;
                if line.kind == LineKind::Added {
                    // Its `\ No newline at end of file` goes with it.
                    skipped_no_newline = Some(index + 1);
                }
            }
        }
        body.append(&mut pending);
        body
    }
}

impl PatchLine {
    fn is_change(&self) -> bool {
        matches!(self.kind, LineKind::Added | LineKind::Deleted)
    }
}

fn body_line_kind(line: &str) -> LineKind {
    match line.as_bytes().first() {
        Some(b'+') => LineKind::Added,
        Some(b'-') => LineKind::Deleted,
        Some(b'\\') => LineKind::NoNewline,
        _ => LineKind::Context,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    fn numbered(kind: LineKind, new_line: u32, old_line: u32) -> NumberedLine {
        NumberedLine {
            kind,
            new_line,
            old_line,
        }
    }

    #[test]
    fn numbers_an_excerpt_without_old_or_new_lines_as_git_does() {
        let excerpt = |lines: &[&str], kind| {
            let patch = Patch::parse(lines).expect("it parses");
            patch.excerpt(|line| line.kind == kind).to_text()
        };
        let replaced = ["@@ -5,3 +5,3 @@", " a", "-b", "+c", " d"];
        assert_eq!(excerpt(&replaced, LineKind::Added), "@@ -6,0 +6 @@\n+c\n");
        assert_eq!(
            excerpt(&replaced, LineKind::Deleted),
            "@@ -6,1 +5,0 @@\n-b\n"
        );
        let without_context = ["@@ -5,0 +6 @@", "+c"];
        assert_eq!(
            excerpt(&without_context, LineKind::Added),
            "@@ -5,0 +6 @@\n+c\n"
        );
        let new_file = ["@@ -0,0 +1,2 @@", "+a", "+b"];
        assert_eq!(
            excerpt(&new_file, LineKind::Added),
            "@@ -0,0 +1,2 @@\n+a\n+b\n"
        );
    }

    #[test]
    fn numbers_each_line() {
        use LineKind::*;
        let patch = Patch::parse(&[
            "diff --git a/f b/f",
            "--- a/f",
            "+++ b/f",
            "@@ -1,4 +1,3 @@",
            " apple",
            "-grape",
            "-pear",
            "+kiwi",
            " lemon",
            "@@ -10 +9,2 @@ fn foo() {",
            " ctx",
            "+added",
            "\\ No newline at end of file",
        ])
        .expect("a patch");
        assert!(patch.is_well_formed());
        assert_eq!(
            patch.numbered_lines(),
            [
                numbered(Header, 1, 1),
                numbered(Header, 1, 1),
                numbered(Header, 1, 1),
                numbered(HunkHeader, 1, 1),
                numbered(Context, 1, 1),
                // Consecutive deletions share the new file's line.
                numbered(Deleted, 2, 2),
                numbered(Deleted, 2, 3),
                numbered(Added, 2, 4),
                numbered(Context, 3, 4),
                numbered(HunkHeader, 9, 10),
                numbered(Context, 9, 10),
                numbered(Added, 10, 11),
                numbered(NoNewline, 11, 11),
            ]
        );
    }

    #[test]
    fn well_formed() {
        let scenarios = [
            (
                "matching its header",
                vec!["@@ -1,2 +1,2 @@", " a", "-b", "+c"],
                true,
                true,
            ),
            (
                "lengths of 1 left out",
                vec!["@@ -1 +1 @@", "-b", "+c"],
                true,
                true,
            ),
            (
                "an empty line is context",
                vec!["@@ -1,2 +1,2 @@", "", "-b", "+c"],
                true,
                true,
            ),
            ("cut short", vec!["@@ -1,3 +1,3 @@", " a"], false, true),
            // A gutter in front of the markers makes every line read as context.
            (
                "restructured",
                vec!["@@ -1,2 +1,1 @@", "  1 │ a", "  2 │-b"],
                false,
                false,
            ),
        ];
        for (name, lines, well_formed, so_far) in scenarios {
            let patch = Patch::parse(&lines).expect("a patch");
            assert_eq!(patch.is_well_formed(), well_formed, "{name}");
            assert_eq!(patch.is_well_formed_so_far(), so_far, "{name}");
        }
    }

    #[test]
    fn only_the_last_hunk_may_be_cut_short() {
        let patch = Patch::parse(&["@@ -1,3 +1,3 @@", " a", "@@ -9 +9 @@", " z"]).expect("a patch");
        assert!(!patch.is_well_formed_so_far());
    }

    #[test]
    fn a_line_that_reads_like_a_hunk_header_but_is_none() {
        assert_eq!(Patch::parse(&["@@ not a hunk"]), None);
    }
    const SIMPLE: &str = "\
diff --git a/filename b/filename
index dcd3485..1ba5540 100644
--- a/filename
+++ b/filename
@@ -1,5 +1,5 @@
 apple
-orange
+grape
 ...
 ...
 ...
";

    const ADD_NEWLINE_AT_END: &str = "\
diff --git a/filename b/filename
index 80a73f1..e48a11c 100644
--- a/filename
+++ b/filename
@@ -60,4 +60,4 @@ grape
 ...
 ...
 ...
-last line
\\ No newline at end of file
+last line
";

    const REMOVE_NEWLINE_AT_END: &str = "\
diff --git a/filename b/filename
index e48a11c..80a73f1 100644
--- a/filename
+++ b/filename
@@ -60,4 +60,4 @@ grape
 ...
 ...
 ...
-last line
+last line
\\ No newline at end of file
";

    const TWO_HUNKS: &str = "\
diff --git a/filename b/filename
index e48a11c..b2ab81b 100644
--- a/filename
+++ b/filename
@@ -1,5 +1,5 @@
 apple
-grape
+orange
 ...
 ...
 ...
@@ -8,6 +8,8 @@ grape
 ...
 ...
 ...
+pear
+lemon
 ...
 ...
 ...
";

    const TWO_CHANGES_IN_ONE_HUNK: &str = "\
diff --git a/filename b/filename
index 9320895..6d79956 100644
--- a/filename
+++ b/filename
@@ -1,5 +1,5 @@
 apple
-grape
+kiwi
 orange
-pear
+banana
 lemon
";

    const NEW_FILE: &str = "\
diff --git a/newfile b/newfile
new file mode 100644
index 0000000..4e680cc
--- /dev/null
+++ b/newfile
@@ -0,0 +1,3 @@
+apple
+orange
+grape
";

    const NEW_LINE_IN_AN_EMPTY_FILE: &str = "\
diff --git a/newfile b/newfile
index e69de29..c6568ea 100644
--- a/newfile
+++ b/newfile
@@ -0,0 +1 @@
+new line
\\ No newline at end of file
";

    fn select(diff: &str, included: &[usize], path: &str, reverse: bool) -> String {
        Patch::parse_text(diff)
            .expect("a patch")
            .select(included, path, reverse)
            .to_text()
    }

    fn range(first: usize, last: usize) -> Vec<usize> {
        (first..=last).collect()
    }

    #[test]
    fn selects_lines() {
        let all = range(0, 100);
        let scenarios: [(&str, &str, Vec<usize>, bool, &str); 20] = [
            ("nothing selected", SIMPLE, vec![], false, ""),
            ("only context selected", SIMPLE, vec![5], false, ""),
            (
                "everything",
                SIMPLE,
                range(0, 11),
                false,
                "--- a/filename\n+++ b/filename\n@@ -1,5 +1,5 @@\n apple\n-orange\n+grape\n ...\n ...\n ...\n",
            ),
            (
                "only the deletion",
                SIMPLE,
                vec![6],
                false,
                "--- a/filename\n+++ b/filename\n@@ -1,5 +1,4 @@\n apple\n-orange\n ...\n ...\n ...\n",
            ),
            (
                "only the addition",
                SIMPLE,
                vec![7],
                false,
                "--- a/filename\n+++ b/filename\n@@ -1,5 +1,6 @@\n apple\n+grape\n orange\n ...\n ...\n ...\n",
            ),
            (
                "adding a newline at the end",
                ADD_NEWLINE_AT_END,
                all.clone(),
                false,
                "--- a/filename\n+++ b/filename\n@@ -60,4 +60,4 @@ grape\n ...\n ...\n ...\n-last line\n\\ No newline at end of file\n+last line\n",
            ),
            (
                "adding a newline at the end, reversed",
                ADD_NEWLINE_AT_END,
                all.clone(),
                true,
                "--- a/filename\n+++ b/filename\n@@ -60,4 +60,4 @@ grape\n ...\n ...\n ...\n-last line\n\\ No newline at end of file\n+last line\n",
            ),
            (
                "removing the newline at the end",
                REMOVE_NEWLINE_AT_END,
                all.clone(),
                false,
                "--- a/filename\n+++ b/filename\n@@ -60,4 +60,4 @@ grape\n ...\n ...\n ...\n-last line\n+last line\n\\ No newline at end of file\n",
            ),
            (
                "removing the newline at the end, reversed",
                REMOVE_NEWLINE_AT_END,
                all.clone(),
                true,
                "--- a/filename\n+++ b/filename\n@@ -60,4 +60,4 @@ grape\n ...\n ...\n ...\n-last line\n+last line\n\\ No newline at end of file\n",
            ),
            (
                "removing the newline at the end, the deletion only",
                REMOVE_NEWLINE_AT_END,
                vec![8],
                false,
                "--- a/filename\n+++ b/filename\n@@ -60,4 +60,3 @@ grape\n ...\n ...\n ...\n-last line\n",
            ),
            (
                "removing the newline at the end, the deletion only, reversed",
                REMOVE_NEWLINE_AT_END,
                vec![8],
                true,
                "--- a/filename\n+++ b/filename\n@@ -60,5 +60,4 @@ grape\n ...\n ...\n ...\n-last line\n last line\n\\ No newline at end of file\n",
            ),
            (
                "removing the newline at the end, the addition only",
                REMOVE_NEWLINE_AT_END,
                vec![9],
                false,
                "--- a/filename\n+++ b/filename\n@@ -60,4 +60,5 @@ grape\n ...\n ...\n ...\n+last line\n last line\n\\ No newline at end of file\n",
            ),
            (
                "removing the newline at the end, the addition only, reversed",
                REMOVE_NEWLINE_AT_END,
                vec![9],
                true,
                "--- a/filename\n+++ b/filename\n@@ -60,3 +60,4 @@ grape\n ...\n ...\n ...\n+last line\n\\ No newline at end of file\n",
            ),
            (
                "two whole hunks",
                TWO_HUNKS,
                all.clone(),
                false,
                "--- a/filename\n+++ b/filename\n@@ -1,5 +1,5 @@\n apple\n-grape\n+orange\n ...\n ...\n ...\n@@ -8,6 +8,8 @@ grape\n ...\n ...\n ...\n+pear\n+lemon\n ...\n ...\n ...\n",
            ),
            (
                "part of both hunks",
                TWO_HUNKS,
                range(7, 15),
                false,
                "--- a/filename\n+++ b/filename\n@@ -1,5 +1,6 @@\n apple\n+orange\n grape\n ...\n ...\n ...\n@@ -8,6 +9,7 @@ grape\n ...\n ...\n ...\n+pear\n ...\n ...\n ...\n",
            ),
            (
                "a new file",
                NEW_FILE,
                all.clone(),
                false,
                "--- a/newfile\n+++ b/newfile\n@@ -0,0 +1,3 @@\n+apple\n+orange\n+grape\n",
            ),
            (
                "part of a new file",
                NEW_FILE,
                range(6, 7),
                false,
                "--- a/newfile\n+++ b/newfile\n@@ -0,0 +1,2 @@\n+apple\n+orange\n",
            ),
            (
                "a new line in an empty file, reversed",
                NEW_LINE_IN_AN_EMPTY_FILE,
                all,
                true,
                "--- a/newfile\n+++ b/newfile\n@@ -0,0 +1 @@\n+new line\n\\ No newline at end of file\n",
            ),
            (
                "part of a hunk",
                TWO_CHANGES_IN_ONE_HUNK,
                range(6, 7),
                false,
                "--- a/filename\n+++ b/filename\n@@ -1,5 +1,5 @@\n apple\n-grape\n+kiwi\n orange\n pear\n lemon\n",
            ),
            (
                "part of a hunk, reversed",
                TWO_CHANGES_IN_ONE_HUNK,
                range(6, 7),
                true,
                "--- a/filename\n+++ b/filename\n@@ -1,5 +1,5 @@\n apple\n-grape\n+kiwi\n orange\n banana\n lemon\n",
            ),
        ];
        for (name, diff, included, reverse, expected) in scenarios {
            let path = if diff.contains("newfile") {
                "newfile"
            } else {
                "filename"
            };
            assert_eq!(select(diff, &included, path, reverse), expected, "{name}");
        }
    }

    const CHANGE_BLOCK: &str = "\
diff --git a/filename b/filename
index 0000000..1111111 100644
--- a/filename
+++ b/filename
@@ -1,5 +1,6 @@
 head
-old1
-old2
-old3
+new1
+new2
+new3
+new4
 tail
";

    #[test]
    fn an_addition_selected_with_a_deletion_replaces_it() {
        // old1 to old3 are 6 to 8, and new1 to new4 9 to 12.
        let scenarios = [
            (
                "the first pair",
                vec![6, 9],
                "@@ -1,5 +1,5 @@\n head\n-old1\n+new1\n old2\n old3\n tail\n",
            ),
            (
                "the middle pair",
                vec![7, 10],
                "@@ -1,5 +1,5 @@\n head\n old1\n-old2\n+new2\n old3\n tail\n",
            ),
            (
                "a deletion alone, in the middle",
                vec![7],
                "@@ -1,5 +1,4 @@\n head\n old1\n-old2\n old3\n tail\n",
            ),
            (
                "an addition after the pair",
                vec![6, 9, 12],
                "@@ -1,5 +1,6 @@\n head\n-old1\n+new1\n+new4\n old2\n old3\n tail\n",
            ),
            (
                "an addition after the deletions, with the middle pair",
                vec![7, 10, 12],
                "@@ -1,5 +1,6 @@\n head\n old1\n-old2\n+new2\n+new4\n old3\n tail\n",
            ),
        ];
        for (name, included, hunk) in scenarios {
            assert_eq!(
                select(CHANGE_BLOCK, &included, "filename", false),
                format!("--- a/filename\n+++ b/filename\n{hunk}"),
                "{name}"
            );
        }
    }

    #[test]
    fn finds_where_lines_are_after_a_diff() {
        // lazygit's `TestAdjustLineNumber`: the contents of the new file are its line numbers.
        let diff =
            "--- old.txt\n+++ new.txt\n@@ -2,2 +2 @@\n-2a\n-2b\n+2\n@@ -5,0 +5,2 @@\n+5\n+6\n";
        let after: Vec<u32> = (1..=7).map(|line| crate::line_after(diff, line)).collect();
        assert_eq!(after, [1, 2, 2, 3, 4, 7, 8]);
        assert_eq!(crate::line_after("", 3), 3, "unchanged");
    }

    #[test]
    fn finds_change_lines() {
        let patch = Patch::parse_text(TWO_CHANGES_IN_ONE_HUNK).expect("a patch");
        let added = |line| ChangeLine {
            line,
            deleted: false,
        };
        let deleted = |line| ChangeLine {
            line,
            deleted: true,
        };
        assert_eq!(patch.change_count(), 4);
        assert_eq!(
            patch.change_line_indices(&[deleted(4), added(2), deleted(2), added(2), added(9)]),
            [9, 7, 6],
            "each once, in the order given, without lines the diff has no change for"
        );
    }
}

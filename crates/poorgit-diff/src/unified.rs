//! Reading the rows of a rendering that has no OSC 1717 records as git's unified diff.

use std::sync::LazyLock;

use regex::Regex;

use crate::patch::{self, Patch};
use crate::{DiffLine, Kind};

const DIFF_GIT: &str = "diff --git ";

/// The line a submodule's section opens with, capturing its path. git writes one of two kinds:
/// the commit it is checked out at moved (`Submodule sub a32f27c..2d9f921:`, with `...` where
/// the move is no fast-forward, ` (rewind)` where it goes backwards, and a message in brackets
/// in place of the colon where the two commits can't both be read), or its working tree is
/// dirty (`Submodule sub contains untracked content`).
///
/// git writes the path unquoted, so it is captured greedily: a path that itself ends in
/// something reading like a range of commits is told apart by taking the last range on the line.
static SUBMODULE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"^Submodule (.+) (?:contains (?:untracked|modified) content|[0-9a-f]+\.{2,3}[0-9a-f]+(?: \(.*\))?:?)$",
    )
    .expect("the pattern is valid")
});

/// What each row shows, 1:1 with `rows`. A row above the first file's section, or in a section
/// that isn't a well-formed unified diff, shows nothing we can place.
pub(crate) fn diff_lines(rows: &[String]) -> Vec<Option<DiffLine>> {
    let mut lines = vec![None; rows.len()];
    let mut start = 0;
    while start < rows.len() {
        if !starts_section(&rows[start]) {
            start += 1;
            continue;
        }
        let end = section_end(rows, start);
        if let Some(section) = read_section(&rows[start..end], end == rows.len()) {
            for (line, read) in lines[start..end].iter_mut().zip(section) {
                *line = Some(read);
            }
        }
        start = end;
    }
    lines
}

/// Where the section opening at `start` ends. A file's section runs to the next one. A
/// submodule's runs only as far as what git writes for it, the line naming it and the log of
/// the commits it moved over, since a renderer passes those through but prints nothing below
/// them that a section could end at.
fn section_end(rows: &[String], start: usize) -> usize {
    let next = start + 1;
    let rest = rows.get(next..).unwrap_or_default();
    let len = if submodule_path(&rows[start]).is_some() {
        rest.iter()
            .position(|row| !row.starts_with("  > ") && !row.starts_with("  < "))
    } else {
        rest.iter().position(|row| starts_section(row))
    };
    next + len.unwrap_or(rest.len())
}

fn starts_section(row: &str) -> bool {
    row.starts_with(DIFF_GIT) || submodule_path(row).is_some()
}

fn submodule_path(row: &str) -> Option<&str> {
    // Tested first so that the pattern runs over next to no rows.
    if !row.starts_with("Submodule ") {
        return None;
    }
    Some(SUBMODULE.captures(row)?.get(1)?.as_str())
}

/// Reads one file's section, 1:1 with `rows`. `None` when it has no path we can read or isn't a
/// well-formed unified diff: the renderer restructured it, and acting on a mis-parse would land
/// on the wrong line.
///
/// `ends_the_rows` says the section runs to the end of what we were given, where a diff we have
/// only part of breaks off, so its last hunk is held only to what has arrived.
fn read_section(rows: &[String], ends_the_rows: bool) -> Option<Vec<DiffLine>> {
    let path = section_path(rows)?;
    // A diff ending in a line feed gives an empty last row, which belongs to no hunk.
    let rows = match rows.split_last() {
        Some((last, rest)) if last.is_empty() => rest,
        _ => rows,
    };
    let patch = Patch::parse(rows)?;
    let well_formed = if ends_the_rows {
        patch.is_well_formed_so_far()
    } else {
        patch.is_well_formed()
    };
    if !well_formed {
        return None;
    }
    let lines = patch
        .numbered_lines()
        .into_iter()
        .map(|line| {
            let kind = match line.kind {
                patch::LineKind::Header => Kind::FileHeader,
                patch::LineKind::HunkHeader => Kind::HunkHeader {
                    new_line: line.new_line,
                },
                patch::LineKind::Added => Kind::Added {
                    new_line: line.new_line,
                },
                patch::LineKind::Deleted => Kind::Deleted {
                    new_line: line.new_line,
                    old_line: line.old_line,
                },
                patch::LineKind::Context => Kind::Context {
                    new_line: Some(line.new_line),
                },
                patch::LineKind::NoNewline => Kind::NoNewline,
            };
            DiffLine {
                path: path.clone(),
                kind,
                entity: None,
            }
        })
        .collect();
    Some(lines)
}

/// The path a section is of, relative to the repo root. A submodule's is on the line its section
/// opens with. A file's comes from the `+++` line, or the `---` line where the file was deleted.
/// A section without those has no hunks: a rename or copy without a content change, a mode
/// change, or a binary file. Its path comes from the `rename to` or `copy to` line, or failing
/// that from the `diff --git` line.
fn section_path(rows: &[String]) -> Option<String> {
    let first = rows.first()?;
    if let Some(path) = submodule_path(first) {
        return Some(path.to_owned());
    }
    let (mut old, mut new, mut copied_or_renamed) = (None, None, None);
    for row in rows.iter().take_while(|row| !row.starts_with("@@")) {
        if let Some(field) = row.strip_prefix("+++ ") {
            new = header_field_path(field);
        } else if let Some(field) = row.strip_prefix("--- ") {
            old = header_field_path(field);
        } else if let Some(field) = row
            .strip_prefix("rename to ")
            .or_else(|| row.strip_prefix("copy to "))
        {
            copied_or_renamed = unquote(field);
        }
    }
    let real = |path: Option<String>| path.filter(|path| path != "/dev/null");
    real(new)
        .or_else(|| real(old))
        .or(copied_or_renamed)
        .or_else(|| diff_git_path(first))
}

/// The path a field of a diff header names: the part after `--- ` or `+++ `, or one of the two
/// paths on the `diff --git` line. `None` for one we can't decode, since pointing at a path that
/// doesn't exist is worse than pointing at none.
fn header_field_path(field: &str) -> Option<String> {
    let path = unquote(field)?;
    if path == "/dev/null" {
        return Some(path);
    }
    // git puts a prefix in front of each path: `a/` and `b/`, or with `diff.mnemonicPrefix` a
    // letter for what is compared, such as `i/` for the index and `w/` for the working tree.
    // Either way it is the first component, which `git apply` strips too.
    let (_, rest) = path.split_once('/')?;
    Some(rest.to_owned())
}

/// The path of a `diff --git` line whose two paths are the same. A path may contain spaces, so,
/// like `git apply`, it splits the line at the space where both halves name the same path once
/// their prefixes are stripped.
fn diff_git_path(row: &str) -> Option<String> {
    let rest = row.strip_prefix(DIFF_GIT)?;
    rest.match_indices(' ').find_map(|(i, _)| {
        let path = header_field_path(&rest[i + 1..])?;
        (header_field_path(&rest[..i]).as_ref() == Some(&path)).then_some(path)
    })
}

/// Decodes a path as git spells it in a diff header: plain; ended by a tab when it contains a
/// space; or C-quoted as a whole when it contains bytes git won't print raw, which with
/// `core.quotePath` (the default) is every non-ASCII one, so `café` arrives as
/// `"b/caf\303\251"`. `None` for a quoted path we can't decode.
fn unquote(field: &str) -> Option<String> {
    let field = field.strip_suffix('\t').unwrap_or(field);
    let Some(quoted) = field.strip_prefix('"') else {
        return Some(field.to_owned());
    };
    let mut bytes = Vec::with_capacity(quoted.len());
    let mut rest = quoted.as_bytes();
    loop {
        let (&byte, tail) = rest.split_first()?;
        rest = tail;
        match byte {
            b'"' => break,
            b'\\' => {
                let (&escape, tail) = rest.split_first()?;
                rest = tail;
                bytes.push(match escape {
                    b'a' => 0x07,
                    b'b' => 0x08,
                    b't' => b'\t',
                    b'n' => b'\n',
                    b'v' => 0x0b,
                    b'f' => 0x0c,
                    b'r' => b'\r',
                    b'"' | b'\\' => escape,
                    b'0'..=b'7' => {
                        let (digits, tail) = rest.split_at_checked(2)?;
                        rest = tail;
                        let value = std::iter::once(&escape).chain(digits).try_fold(
                            0u32,
                            |value, &digit| {
                                (b'0'..=b'7')
                                    .contains(&digit)
                                    .then(|| value * 8 + u32::from(digit - b'0'))
                            },
                        )?;
                        u8::try_from(value).ok()?
                    }
                    _ => return None,
                });
            }
            _ => bytes.push(byte),
        }
    }
    if !rest.is_empty() {
        return None;
    }
    String::from_utf8(bytes).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    /// A two-file commit's diff. `file1.go` has two consecutive deletions sharing a new file's
    /// line; `dir/file2.go` has two consecutive additions.
    const TWO_FILES: &str = "\
diff --git a/file1.go b/file1.go
index 1111111..2222222 100644
--- a/file1.go
+++ b/file1.go
@@ -1,4 +1,2 @@
 apple
-grape
-pear
 lemon
diff --git a/dir/file2.go b/dir/file2.go
index 3333333..4444444 100644
--- a/dir/file2.go
+++ b/dir/file2.go
@@ -10,2 +9,4 @@ func foo() {
 ctx
+added1
+added2
 ctx2";

    fn rows(text: &str) -> Vec<String> {
        text.lines().map(String::from).collect()
    }

    fn line(path: &str, kind: Kind) -> Option<DiffLine> {
        Some(DiffLine {
            path: path.to_owned(),
            kind,
            entity: None,
        })
    }

    fn at(text: &str, row: usize) -> Option<DiffLine> {
        diff_lines(&rows(text)).get(row).cloned().flatten()
    }

    #[test]
    fn two_files() {
        let scenarios = [
            ("file header", 0, line("file1.go", Kind::FileHeader)),
            (
                "hunk header",
                4,
                line("file1.go", Kind::HunkHeader { new_line: 1 }),
            ),
            (
                "context",
                5,
                line("file1.go", Kind::Context { new_line: Some(1) }),
            ),
            (
                "first deletion",
                6,
                line(
                    "file1.go",
                    Kind::Deleted {
                        new_line: 2,
                        old_line: 2,
                    },
                ),
            ),
            (
                "second deletion",
                7,
                line(
                    "file1.go",
                    Kind::Deleted {
                        new_line: 2,
                        old_line: 3,
                    },
                ),
            ),
            (
                "first addition",
                15,
                line("dir/file2.go", Kind::Added { new_line: 10 }),
            ),
            (
                "second addition",
                16,
                line("dir/file2.go", Kind::Added { new_line: 11 }),
            ),
            ("out of range", 999, None),
        ];
        for (name, row, expected) in scenarios {
            assert_eq!(at(TWO_FILES, row), expected, "{name}");
        }
    }

    #[test]
    fn renames() {
        // Without a content change there are no hunks and no `+++`/`---` lines.
        let pure = "\
diff --git a/old.go b/new.go
similarity index 100%
rename from old.go
rename to new.go";
        assert_eq!(at(pure, 2), line("new.go", Kind::FileHeader));

        let modified = "\
diff --git a/old.go b/new.go
similarity index 62%
rename from old.go
rename to new.go
index 1111111..2222222 100644
--- a/old.go
+++ b/new.go
@@ -1,2 +1,2 @@
 apple
-grape
+kiwi";
        assert_eq!(
            at(modified, 10),
            line("new.go", Kind::Added { new_line: 2 })
        );
    }

    #[test]
    fn a_deleted_file_is_named_by_its_old_path() {
        let deleted = "\
diff --git a/gone.go b/gone.go
deleted file mode 100644
index 1111111..0000000
--- a/gone.go
+++ /dev/null
@@ -1,2 +0,0 @@
-apple
-grape";
        assert_eq!(
            at(deleted, 7),
            line(
                "gone.go",
                Kind::Deleted {
                    new_line: 0,
                    old_line: 2
                }
            )
        );
    }

    #[test]
    fn a_submodule_ends_the_section_above_and_is_a_header_throughout() {
        let text = "\
diff --git a/file.txt b/file.txt
index 1111111..2222222 100644
--- a/file.txt
+++ b/file.txt
@@ -1,2 +1,3 @@
 hello
 world
+world
Submodule modules/xyz a32f27c..2d9f921:
  > bump the thing";
        assert_eq!(at(text, 8), line("modules/xyz", Kind::FileHeader));
        assert_eq!(at(text, 9), line("modules/xyz", Kind::FileHeader));
        assert_eq!(at(text, 7), line("file.txt", Kind::Added { new_line: 3 }));
    }

    #[test]
    fn a_submodule_section_ends_with_what_git_writes_for_it() {
        // A renderer passes git's lines for a submodule through but prints nothing below them
        // that a section could end at; the rows below belong to other files.
        let lines = diff_lines(&rows(
            "\
Submodule modules/xyz a32f27c..2d9f921:
  > bump the thing

products/a.txt

 one
 two",
        ));
        assert_eq!(lines[0], line("modules/xyz", Kind::FileHeader));
        assert_eq!(lines[1], line("modules/xyz", Kind::FileHeader));
        assert!(lines[2..].iter().all(Option::is_none), "{lines:?}");
    }

    #[test]
    fn submodule_paths() {
        let scenarios = [
            (
                "moved on",
                "Submodule modules/xyz a32f27c..2d9f921:",
                Some("modules/xyz"),
            ),
            (
                "moved back",
                "Submodule modules/xyz 2d9f921..a32f27c (rewind):",
                Some("modules/xyz"),
            ),
            (
                "moved sideways",
                "Submodule modules/xyz a32f27c...2d9f921:",
                Some("modules/xyz"),
            ),
            (
                "added",
                "Submodule modules/xyz 0000000...2d9f921 (new submodule)",
                Some("modules/xyz"),
            ),
            (
                "removed",
                "Submodule modules/xyz a32f27c...0000000 (submodule deleted)",
                Some("modules/xyz"),
            ),
            (
                "commits missing",
                "Submodule modules/xyz a32f27c...2d9f921 (commits not present)",
                Some("modules/xyz"),
            ),
            (
                "dirty",
                "Submodule modules/xyz contains modified content",
                Some("modules/xyz"),
            ),
            (
                "something new in it",
                "Submodule modules/xyz contains untracked content",
                Some("modules/xyz"),
            ),
            (
                "a path with a space",
                "Submodule my modules/xyz a32f27c..2d9f921:",
                Some("my modules/xyz"),
            ),
            (
                "a path reading like a range",
                "Submodule a32f27c..2d9f921 deadbee..fa1afe1:",
                Some("a32f27c..2d9f921"),
            ),
            // A line of a file is indented by the column giving its side.
            (
                "a line of a file",
                " Submodule modules/xyz contains modified content",
                None,
            ),
            (
                "something else entirely",
                "Submodule support was added",
                None,
            ),
        ];
        for (name, row, expected) in scenarios {
            assert_eq!(submodule_path(row), expected, "{name}");
        }
    }

    #[test]
    fn not_a_diff() {
        assert!(
            diff_lines(&rows("some\nlines\nthat\nare not a diff"))
                .iter()
                .all(Option::is_none)
        );
    }

    #[test]
    fn a_gutter_in_front_of_the_markers_is_not_read() {
        // Every body line reads as context and no longer matches the hunk header: refuse
        // rather than return a confident mis-parse.
        let mangled = "\
diff --git a/file1.txt b/file1.txt
index 1111111..2222222 100644
--- a/file1.txt
+++ b/file1.txt
@@ -1,5 +1,3 @@
  1 ⋮  1 │ apple
  2 ⋮    │-grape
  3 ⋮    │-pear
  4 ⋮  2 │ lemon
  5 ⋮  3 │ mango";
        assert!(diff_lines(&rows(mangled)).iter().all(Option::is_none));
    }

    #[test]
    fn a_diff_read_in_part() {
        let all = rows(TWO_FILES);

        // A long diff arrives a screenful at a time, breaking off part way through a hunk. The
        // rows that arrived are read all the same.
        let cut_short = &all[..all.len() - 1];
        assert_eq!(
            diff_lines(cut_short)[15],
            line("dir/file2.go", Kind::Added { new_line: 10 })
        );

        // Only the section the rows break off in: one that another follows is all there, so a
        // hunk short of its header means the rendering restructured it.
        let short_first_section: Vec<String> = all[..8].iter().chain(&all[9..]).cloned().collect();
        assert_eq!(diff_lines(&short_first_section)[5], None);
    }

    #[test]
    fn a_final_empty_row_is_no_line() {
        let mut text = rows(TWO_FILES);
        text.push(String::new());
        let lines = diff_lines(&text);
        assert_eq!(
            lines[16],
            line("dir/file2.go", Kind::Added { new_line: 11 })
        );
        assert_eq!(lines[18], None);
    }

    #[test]
    fn header_field_paths() {
        let scenarios = [
            ("new side", "b/file.go", Some("file.go")),
            ("old side", "a/file.go", Some("file.go")),
            ("a missing file", "/dev/null", Some("/dev/null")),
            ("in a directory", "b/dir/file.go", Some("dir/file.go")),
            // `diff.mnemonicPrefix` names the two sides by what they are.
            ("index side", "i/file.go", Some("file.go")),
            ("working tree side", "w/file.go", Some("file.go")),
            ("no prefix", "file.go", None),
            // git ends the field with a tab when the path has a space in it.
            ("a space", "b/with space.go\t", Some("with space.go")),
            // With `core.quotePath` (the default) every non-ASCII byte is escaped, and the
            // field is quoted as a whole, prefix included.
            ("non-ASCII", r#""b/caf\303\251.go""#, Some("café.go")),
            (
                "non-ASCII with a space",
                "\"b/caf\\303\\251 x.go\"\t",
                Some("café x.go"),
            ),
            ("a double quote", r#""b/we\"ird.go""#, Some("we\"ird.go")),
            (
                "a backslash",
                r#""b/back\\slash.go""#,
                Some("back\\slash.go"),
            ),
            ("a tab", r#""b/tab\there.go""#, Some("tab\there.go")),
            ("unterminated", r#""b/unterminated"#, None),
            ("text after the quote", r#""b/x.go"y"#, None),
            ("an octal escape cut short", r#""b/caf\30""#, None),
            ("an unknown escape", r#""b/\q.go""#, None),
            (
                "a mnemonic prefix",
                r#""w/caf\303\251.go""#,
                Some("café.go"),
            ),
        ];
        for (name, field, expected) in scenarios {
            assert_eq!(header_field_path(field).as_deref(), expected, "{name}");
        }
    }

    #[test]
    fn diff_git_paths() {
        let scenarios = [
            (
                "default prefixes",
                "diff --git a/file.go b/file.go",
                Some("file.go"),
            ),
            (
                "mnemonic prefixes",
                "diff --git i/file.go w/file.go",
                Some("file.go"),
            ),
            (
                "a path with a space",
                "diff --git i/my file.go w/my file.go",
                Some("my file.go"),
            ),
            (
                "a path that looks like it holds the other",
                "diff --git i/x w/y w/x w/y",
                Some("x w/y"),
            ),
            (
                "quoted paths",
                r#"diff --git "i/caf\303\251.go" "w/caf\303\251.go""#,
                Some("café.go"),
            ),
            // A rename, named by its `rename to` line.
            ("different paths", "diff --git c/old.go i/new.go", None),
        ];
        for (name, row, expected) in scenarios {
            assert_eq!(diff_git_path(row).as_deref(), expected, "{name}");
        }
    }

    #[test]
    fn mnemonic_prefixes() {
        // git names the sides of the working tree's diff i/ and w/, the staged diff's c/ and i/.
        let modified = "\
diff --git i/file.go w/file.go
index 1111111..2222222 100644
--- i/file.go
+++ w/file.go
@@ -1,2 +1,2 @@
 apple
-grape
+kiwi";
        assert_eq!(
            at(modified, 7),
            line("file.go", Kind::Added { new_line: 2 })
        );

        let mode_change = "\
diff --git i/run.sh w/run.sh
old mode 100644
new mode 100755";
        assert_eq!(at(mode_change, 2), line("run.sh", Kind::FileHeader));

        // The two paths of the `diff --git` line differ, so the path is the `copy to` line's.
        let copied = "\
diff --git c/run.sh i/copy of run.sh
similarity index 100%
copy from run.sh
copy to copy of run.sh";
        assert_eq!(at(copied, 2), line("copy of run.sh", Kind::FileHeader));
    }

    #[test]
    fn quoted_paths() {
        let renamed = [
            r#"diff --git "a/caf\303\251 old.go" "b/caf\303\251 new.go""#,
            "similarity index 62%",
            r#"rename from "caf\303\251 old.go""#,
            r#"rename to "caf\303\251 new.go""#,
            "index 1111111..2222222 100644",
            "--- \"a/caf\\303\\251 old.go\"\t",
            "+++ \"b/caf\\303\\251 new.go\"\t",
            "@@ -1,2 +1,2 @@",
            " apple",
            "-grape",
            "+kiwi",
        ]
        .map(String::from);
        assert_eq!(
            diff_lines(&renamed)[10],
            line("café new.go", Kind::Added { new_line: 2 })
        );
        // Without a content change, both paths on the `diff --git` line are quoted.
        assert_eq!(
            diff_lines(&renamed[..4])[2],
            line("café new.go", Kind::FileHeader)
        );
    }

    #[test]
    fn rows_above_the_first_file_are_no_line() {
        // A commit message and diffstat, as `git show` prints them.
        let text = format!("commit 1234567\n\n    do a thing\n\n file1.go | 2 --\n\n{TWO_FILES}");
        let lines = diff_lines(&rows(&text));
        assert!(lines[..6].iter().all(Option::is_none));
        assert_eq!(lines[6], line("file1.go", Kind::FileHeader));
        assert_eq!(
            lines[6 + 16],
            line("dir/file2.go", Kind::Added { new_line: 11 })
        );
    }

    #[test]
    fn no_newline_at_end_of_file() {
        let text = "\
diff --git a/f b/f
--- a/f
+++ b/f
@@ -1 +1 @@
-a
\\ No newline at end of file
+b";
        assert_eq!(at(text, 5), line("f", Kind::NoNewline));
        assert_eq!(at(text, 6), line("f", Kind::Added { new_line: 1 }));
    }
}

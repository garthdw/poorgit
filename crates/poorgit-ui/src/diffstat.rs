//! Links from the diffstat a diff opens with to each file's diff, as the fork's
//! `diff_stat_links.go` makes them: a long diff's file is gone to by clicking the line that
//! names it.

use std::sync::LazyLock;

use osc1717e::Record;
use poorgit_term::Row;
use regex::Regex;

/// The schemes of a link to a file of the diff the pane shows. The fork links git's diffstat
/// with lazygit's, and a renderer may link its own with either.
pub const SCHEMES: [&str; 2] = ["lazygit-diff-file://", "poorgit-diff-file://"];

/// A line of a diffstat: the file's name, padded out to the longest, then the number of lines
/// it changes, or `Bin` for a binary file. The name is greedy, so that a name containing ` | `
/// itself ends at the last separator.
static ENTRY: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^ (.*[^ ]) +\| +(?:Bin|\d+)").expect("the pattern is valid"));

/// Links the file name of each entry of the diffstat `rows` open with, if they open with one.
/// The diffstat ends at the first line that is no entry of it, and the diff proper begins at
/// git's header for a file or a row a renderer states a line of the diff for.
pub fn link_entries(rows: &mut [Row]) {
    let mut in_diffstat = false;
    for row in rows {
        if row.text.starts_with("diff --")
            || row
                .records
                .iter()
                .any(|record| matches!(record, Record::Line(_)))
        {
            return;
        }
        let Some((start, end)) = entry(&row.text) else {
            if in_diffstat {
                return;
            }
            continue;
        };
        in_diffstat = true;
        let link = format!("{}{}", SCHEMES[0], &row.text[start..end]);
        row.link(start..end, &link);
    }
}

/// Where the name of the file a diffstat entry states is in `line`.
fn entry(line: &str) -> Option<(usize, usize)> {
    if !line.starts_with(' ') || !line.contains('|') {
        return None;
    }
    let name = ENTRY.captures(line)?.get(1)?;
    Some((name.start(), name.end()))
}

/// Which of `paths` a diffstat entry names, as the fork's `fileNamedByDiffStatEntry`: the
/// diffstat cuts a long path off on the left behind `...`, and writes a rename as
/// `dir/{old => new}/file`, so the name is looked for whole, then as the end of a path, and
/// taken only where it names one file.
pub fn file_named(entry: &str, paths: &[&str]) -> Option<usize> {
    let name = renamed_to(entry.trim());
    let the_one = |matches: &dyn Fn(&str) -> bool| {
        let mut found = paths.iter().enumerate().filter(|(_, path)| matches(path));
        match (found.next(), found.next()) {
            (Some((index, _)), None) => Some(index),
            _ => None,
        }
    };
    the_one(&|path| path == name).or_else(|| {
        let tail = name.strip_prefix("...").unwrap_or(&name);
        the_one(&|path| path.ends_with(tail))
    })
}

/// The path a rename's entry leaves the file at, or the entry of any other file.
fn renamed_to(entry: &str) -> String {
    const ARROW: &str = " => ";
    let Some(at) = entry.find(ARROW) else {
        return entry.to_owned();
    };
    let shared = entry[..at].find('{').map_or("", |brace| &entry[..brace]);
    let renamed = &entry[at + ARROW.len()..];
    match renamed.find('}') {
        Some(closing) => format!("{shared}{}{}", &renamed[..closing], &renamed[closing + 1..]),
        None => renamed.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    fn rows(lines: &[&str]) -> Vec<Row> {
        lines.iter().map(|&line| Row::from(line)).collect()
    }

    fn links(rows: &[Row]) -> Vec<Option<(&str, &str)>> {
        rows.iter()
            .map(|row| {
                row.line(0)
                    .find_map(|(text, format)| Some((text, format.link.as_deref()?)))
            })
            .collect()
    }

    #[test]
    fn links_the_names_of_a_commits_diffstat() {
        let mut shown = rows(&[
            "commit 1234",
            "    subject",
            "",
            " src/a.rs    | 3 ++-",
            " img.png     | Bin 0 -> 12 bytes",
            " 2 files changed",
            " later.rs | 1 +",
            "diff --git a/src/a.rs b/src/a.rs",
        ]);
        link_entries(&mut shown);
        assert_eq!(
            links(&shown),
            [
                None,
                None,
                None,
                Some(("src/a.rs", "lazygit-diff-file://src/a.rs")),
                Some(("img.png", "lazygit-diff-file://img.png")),
                None,
                None,
                None
            ],
            "the diffstat ends at its summary"
        );
    }

    #[test]
    fn links_nothing_in_a_diff_without_a_diffstat() {
        let mut shown = rows(&["diff --git a/a b/a", " x | 1 +"]);
        link_entries(&mut shown);
        assert_eq!(links(&shown), [None, None]);
    }

    #[test]
    fn finds_the_file_a_shortened_or_renamed_entry_names() {
        let paths = ["src/one/a.rs", "src/two/a.rs", "lib/new.rs", "docs/b.md"];
        assert_eq!(file_named("docs/b.md", &paths), Some(3));
        assert_eq!(file_named(".../two/a.rs", &paths), Some(1));
        assert_eq!(file_named(".../a.rs", &paths), None, "two files end so");
        assert_eq!(file_named("lib/{old.rs => new.rs}", &paths), Some(2));
        assert_eq!(file_named("old/x => docs/b.md", &paths), Some(3));
        assert_eq!(file_named("gone.rs", &paths), None);
    }
}

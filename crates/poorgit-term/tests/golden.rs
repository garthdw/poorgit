//! Real renderer output, captured by `scripts/capture-renderer-fixtures.sh`, read through the
//! diff pane's terminal. Each snapshot shows every row's text, its records, and the runs of
//! cells sharing a style, link and record.
use std::fmt::Write as _;

use libghostty_vt::style::{Style, StyleColor, Underline};
use poorgit_term::{DiffTerminal, Format, Row};

const COLUMNS: u16 = 100;

fn describe(fixture: &str) -> String {
    let output = std::fs::read(format!(
        "{}/tests/fixtures/{fixture}",
        env!("CARGO_MANIFEST_DIR")
    ))
    .expect("fixture");
    let mut terminal = DiffTerminal::new(COLUMNS, 4, true).expect("terminal");
    terminal.write(&output).expect("written");
    let mut description = String::new();
    for (index, row) in terminal.read(true).expect("rows").1.iter().enumerate() {
        describe_row(&mut description, index, row);
    }
    description
}

fn describe_row(description: &mut String, index: usize, row: &Row) {
    let column = |at: usize| row.text[..at].chars().count();
    writeln!(description, "{index:3} {}", row.text.trim_end()).expect("write");
    for (record_index, record) in row.records.iter().enumerate() {
        writeln!(description, "      record {record_index}: {record:?}").expect("write");
    }
    if !row.lines.is_empty() {
        let lines: Vec<_> = row
            .lines
            .iter()
            .map(|line| column(line.start)..column(line.end))
            .collect();
        writeln!(description, "      wrapped {lines:?}").expect("write");
    }
    for line in 0..row.height() {
        if let Some(color) = row.rest(line).and_then(|style| color(style.bg_color)) {
            writeln!(description, "      rest of line {line} bg={color}").expect("write");
        }
    }
    for (text, format) in row.formatted(0..row.text.len()) {
        let attributes = attributes(format);
        let (from, to) = (column(text.start), column(text.end));
        if !attributes.is_empty() {
            writeln!(description, "      {from}..{to} {attributes}").expect("write");
        }
    }
}

fn attributes(format: &Format) -> String {
    let Style {
        fg_color,
        bg_color,
        bold,
        italic,
        faint,
        inverse,
        strikethrough,
        underline,
        ..
    } = format.style;
    let mut attributes = Vec::new();
    if let Some(color) = color(fg_color) {
        attributes.push(format!("fg={color}"));
    }
    if let Some(color) = color(bg_color) {
        attributes.push(format!("bg={color}"));
    }
    for (set, name) in [
        (bold, "bold"),
        (italic, "italic"),
        (faint, "faint"),
        (inverse, "inverse"),
        (strikethrough, "strikethrough"),
        (underline != Underline::None, "underline"),
    ] {
        if set {
            attributes.push(name.to_owned());
        }
    }
    if let Some(record) = format.record {
        attributes.push(format!("record={record:?}"));
    }
    if let Some(link) = &format.link {
        attributes.push(format!("link={link}"));
    }
    attributes.join(" ")
}

fn color(color: StyleColor) -> Option<String> {
    match color {
        StyleColor::None => None,
        StyleColor::Palette(index) => Some(format!("palette({})", index.0)),
        StyleColor::Rgb(rgb) => Some(format!("#{:02x}{:02x}{:02x}", rgb.r, rgb.g, rgb.b)),
    }
}

#[test]
fn semdiff() {
    insta::assert_snapshot!(describe("semdiff.ansi"));
}

#[test]
fn delta_side_by_side() {
    insta::assert_snapshot!(describe("delta-side-by-side.ansi"));
}

#[test]
fn delta_hyperlinks() {
    insta::assert_snapshot!(describe("delta-hyperlinks.ansi"));
}

#[test]
fn difftastic() {
    insta::assert_snapshot!(describe("difftastic.ansi"));
}

#[test]
fn git_long_lines() {
    insta::assert_snapshot!(describe("git-long-lines.ansi"));
}

#[test]
fn semdiff_long_lines() {
    insta::assert_snapshot!(describe("semdiff-long-lines.ansi"));
}

#[test]
fn delta_long_lines() {
    insta::assert_snapshot!(describe("delta-long-lines.ansi"));
}

#[test]
fn delta_side_by_side_long_lines() {
    insta::assert_snapshot!(describe("delta-side-by-side-long-lines.ansi"));
}

#[test]
fn difftastic_long_lines() {
    insta::assert_snapshot!(describe("difftastic-long-lines.ansi"));
}

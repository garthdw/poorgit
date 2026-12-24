//! A row of a file tree.

use poorgit_filetree::{FileTree, Node, Row};
use ratatui::style::Style;
use ratatui::text::{Line, Span};

const EXPANDED_ARROW: &str = "▼";
const COLLAPSED_ARROW: &str = "▶";

pub struct TreeRow<'a> {
    pub tree: &'a FileTree,
    pub row: &'a Row<'a>,
    /// What is known of a file, such as how it changed. A directory has an arrow in its place.
    pub status: Vec<Span<'static>>,
    pub icon: Vec<Span<'static>>,
    pub style: Style,
    /// Says that a generated file is one, in this style.
    pub generated: Option<Style>,
}

impl TreeRow<'_> {
    pub fn line(self) -> Line<'static> {
        let mut spans = vec![Span::raw("  ".repeat(self.row.depth))];
        if self.row.node.file.is_none() {
            spans.push(directory_arrow(self.tree, self.row.node, self.style));
        }
        spans.extend(self.status);
        spans.extend(self.icon);
        spans.push(Span::styled(self.row.name().to_string(), self.style));
        spans.extend(
            self.generated
                .map(|style| Span::styled(" generated", style)),
        );
        Line::from(spans)
    }
}

fn directory_arrow(tree: &FileTree, node: &Node, style: Style) -> Span<'static> {
    let arrow = if tree.is_collapsed(node) {
        COLLAPSED_ARROW
    } else {
        EXPANDED_ARROW
    };
    Span::styled(format!("{arrow} "), style)
}

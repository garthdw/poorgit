//! The graph beside the commits of a `git log`, in the style of the commits panel's rather than
//! of `git log --graph`.

use poorgit_config::Background;
use poorgit_graph::{Layout, Pipe, Span, Symbols, author_color, render_below, render_commit};
use poorgit_term::Margin;

/// Red, green and blue, or `None` for the terminal's own colour.
type Color = Option<[u8; 3]>;

/// Draws the graph beside what `git log --topo-order --parents --pretty=medium` prints, as it
/// comes. The parents are only there to draw it from, so it takes them out.
pub struct LogGraph {
    background: Background,
    symbols: Symbols,
    layout: Layout<String>,
    /// The colour of each commit's lines, by its row.
    colors: Vec<Color>,
    /// The start of a line whose end is yet to come.
    partial: Vec<u8>,
    /// The commit whose lines are held back until the one that names its author, whose colour the
    /// graph takes.
    unattributed: Option<Unattributed>,
    /// What goes in front of the rest of the last commit's lines.
    below: Vec<Span<Color>>,
}

/// A line of the log with the graph in front.
pub(crate) struct DrawnLine {
    /// As terminal output.
    pub output: Vec<u8>,
    /// What carries the graph on if the line is wrapped, and lines its text up.
    pub margin: Margin,
}

struct Unattributed {
    pipes: Vec<Pipe>,
    lines: Vec<Vec<u8>>,
}

impl LogGraph {
    pub fn new(background: Background, symbols: Symbols) -> Self {
        Self {
            background,
            symbols,
            layout: Layout::default(),
            colors: Vec::new(),
            partial: Vec::new(),
            unattributed: None,
            below: Vec::new(),
        }
    }

    /// `output`, the next of git's, with the graph beside it, as far as it can be drawn yet.
    pub(crate) fn draw(&mut self, output: &[u8]) -> Vec<DrawnLine> {
        let mut drawn = Vec::new();
        for piece in output.split_inclusive(|&byte| byte == b'\n') {
            self.partial.extend(piece);
            if piece.ends_with(b"\n") {
                let line = std::mem::take(&mut self.partial);
                self.draw_line(line, &mut drawn);
            }
        }
        drawn
    }

    /// What is left to draw once git has printed everything.
    pub(crate) fn finish(&mut self) -> Vec<DrawnLine> {
        let mut drawn = Vec::new();
        let last = std::mem::take(&mut self.partial);
        if !last.is_empty() {
            self.draw_line(last, &mut drawn);
        }
        self.draw_commit(None, &mut drawn);
        drawn
    }

    fn draw_line(&mut self, line: Vec<u8>, drawn: &mut Vec<DrawnLine>) {
        if let Some(commit) = CommitLine::parse(&line) {
            self.draw_commit(None, drawn);
            let pipes = self.layout.push(commit.hash, commit.parents);
            self.unattributed = Some(Unattributed {
                pipes,
                lines: vec![commit.without_parents],
            });
        } else if let Some(commit) = &mut self.unattributed {
            let color = author_name(&line).map(|name| author_color(&name, self.background));
            commit.lines.push(line);
            if color.is_some() {
                self.draw_commit(color, drawn);
            }
        } else {
            drawn.push(DrawnLine::new(&self.below, &line, &self.below));
        }
    }

    /// Draws the lines held back, if any, of a commit whose author has `color`.
    fn draw_commit(&mut self, color: Color, drawn: &mut Vec<DrawnLine>) {
        let Some(Unattributed { pipes, lines }) = self.unattributed.take() else {
            return;
        };
        self.colors.push(color);
        let color_of = |row: usize| self.colors.get(row).copied().flatten();
        self.below = render_below(&pipes, color_of, None, self.symbols);
        let mut graph = &render_commit(&pipes, color_of, None, self.symbols);
        for line in lines {
            drawn.push(DrawnLine::new(graph, &line, &self.below));
            graph = &self.below;
        }
    }
}

impl DrawnLine {
    /// `line` after `graph`, which goes on as `below`.
    fn new(graph: &[Span<Color>], line: &[u8], below: &[Span<Color>]) -> Self {
        let indent = line.iter().take_while(|&&byte| byte == b' ').count();
        let indent = (" ".repeat(indent), None);
        Self {
            output: [&escaped(graph), line].concat(),
            margin: Margin::new(below.iter().cloned().chain([indent])),
        }
    }
}

/// `spans` as terminal output.
fn escaped(spans: &[Span<Color>]) -> Vec<u8> {
    let text: String = spans
        .iter()
        .map(|(text, color)| match color {
            Some([red, green, blue]) => format!("\x1b[38;2;{red};{green};{blue}m{text}\x1b[m"),
            None => text.clone(),
        })
        .collect();
    text.into_bytes()
}

/// The author's name on a commit's `Author: Name <email>` line.
fn author_name(line: &[u8]) -> Option<String> {
    let author = String::from_utf8_lossy(line.strip_prefix(b"Author: ")?).into_owned();
    let name = author.rsplit_once(" <").map_or(&*author, |(name, _)| name);
    Some(name.trim().to_owned())
}

/// The line that opens a commit: `commit <hash> <parents>`, then its decorations, in colour. No
/// other line starts so, since git indents a commit's message.
struct CommitLine {
    hash: String,
    parents: Vec<String>,
    without_parents: Vec<u8>,
}

impl CommitLine {
    fn parse(line: &[u8]) -> Option<Self> {
        let hashes = without_leading_colors(line).strip_prefix(b"commit ")?;
        let (hash, mut rest) = split_hash(hashes)?;
        let up_to_hash = line.len() - rest.len();
        let mut parents = Vec::new();
        while let Some((parent, after)) = rest.strip_prefix(b" ").and_then(split_hash) {
            parents.push(parent);
            rest = after;
        }
        Some(Self {
            hash,
            parents,
            without_parents: [line.get(..up_to_hash)?, rest].concat(),
        })
    }
}

/// The hash that `text` starts with, and what follows it.
fn split_hash(text: &[u8]) -> Option<(String, &[u8])> {
    let end = text
        .iter()
        .position(|byte| !byte.is_ascii_hexdigit())
        .unwrap_or(text.len());
    let (hash, rest) = text.split_at(end);
    (!hash.is_empty()).then(|| (String::from_utf8_lossy(hash).into_owned(), rest))
}

fn without_leading_colors(mut line: &[u8]) -> &[u8] {
    while let Some(sequence) = line.strip_prefix(b"\x1b[") {
        let Some(end) = sequence.iter().position(|&byte| byte == b'm') else {
            break;
        };
        line = sequence.get(end + 1..).unwrap_or_default();
    }
    line
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    const LOG: &str = "\x1b[33mcommit a1 b2 c3\x1b[m\x1b[33m (\x1b[mmain\x1b[33m)\x1b[m\r\n\
        Merge: b2 c3\r\n\
        Author: Ann <ann@example.com>\r\n\
        \r\n\
        \x20   Merge it\r\n\
        \r\n\
        \x1b[33mcommit c3 b2\x1b[m\r\n\
        Author: Bob <bob@example.com>\r\n\
        \r\n\
        \x20   commit d4 is named here\r\n\
        \r\n\
        \x1b[33mcommit b2\x1b[m\r\n\
        Author: Ann <ann@example.com>\r\n\
        \r\n\
        \x20   Start";

    /// `log` with its graph, given `size` bytes at a time.
    fn drawn(log: &str, size: usize) -> String {
        let mut graph = LogGraph::new(Background::Dark, Symbols::BoxDrawing);
        let mut drawn: Vec<DrawnLine> = log
            .as_bytes()
            .chunks(size)
            .flat_map(|output| graph.draw(output))
            .collect();
        drawn.extend(graph.finish());
        let output: Vec<u8> = drawn.into_iter().flat_map(|line| line.output).collect();
        String::from_utf8_lossy(&output).into_owned()
    }

    fn without_colors(text: &str) -> String {
        let mut parts = text.split("\x1b[");
        let first = parts.next().unwrap_or_default().to_owned();
        parts.fold(first, |plain, part| {
            plain + part.split_once('m').map_or("", |(_, text)| text)
        })
    }

    #[test]
    fn draws_the_graph_beside_every_line_of_a_commit() {
        let plain = without_colors(&drawn(LOG, LOG.len()));
        let lines: Vec<&str> = plain.lines().map(str::trim_end).collect();
        assert_eq!(
            lines,
            [
                "◎─╮ commit a1 (main)",
                "│ │ Merge: b2 c3",
                "│ │ Author: Ann <ann@example.com>",
                "│ │",
                "│ │     Merge it",
                "│ │",
                "│ ○ commit c3",
                "│ │ Author: Bob <bob@example.com>",
                "│ │",
                "│ │     commit d4 is named here",
                "│ │",
                "○─╯ commit b2",
                "    Author: Ann <ann@example.com>",
                "",
                "        Start",
            ]
        );
    }

    #[test]
    fn draws_the_same_however_the_output_is_split() {
        let whole = drawn(LOG, LOG.len());
        for size in [1, 7, 64] {
            assert_eq!(drawn(LOG, size), whole, "{size} bytes at a time");
        }
    }

    #[test]
    fn carries_the_graph_on_beside_a_line_that_wraps() -> anyhow::Result<()> {
        let mut graph = LogGraph::new(Background::Dark, Symbols::BoxDrawing);
        let mut terminal = poorgit_term::DiffTerminal::new(24, 4, true)?;
        let log = LOG.replace("Merge it", "- Merge the branch of the parser");
        for line in graph.draw(log.as_bytes()) {
            terminal.set_margin(line.margin)?;
            terminal.write(&line.output)?;
        }
        let (_, rows) = terminal.read(false)?;
        let shown = |row: usize| -> Vec<String> {
            (0..rows[row].height())
                .map(|line| rows[row].line(line).map(|(text, _)| text).collect())
                .collect()
        };
        assert_eq!(
            shown(4),
            [
                "│ │     - Merge the",
                "│ │     branch of the",
                "│ │     parser"
            ]
        );
        assert_eq!(rows[4].text, "│ │     - Merge the branch of the parser");
        assert_eq!(shown(2), ["│ │ Author: Ann", "│ │ <ann@example.com>"]);
        Ok(())
    }

    #[test]
    fn colours_each_line_by_the_author_it_starts_at() {
        let log = drawn(LOG, LOG.len());
        let line = log.lines().nth(6).unwrap_or_default();
        let colored = |name, text| {
            let [red, green, blue] = author_color(name, Background::Dark);
            format!("\x1b[38;2;{red};{green};{blue}m{text}\x1b[m")
        };
        let graph = colored("Ann", "│ ") + &colored("Bob", "○ ");
        assert!(line.starts_with(&graph), "{line:?}");
    }

    #[test]
    fn leaves_what_is_no_commit_as_it_is() {
        let error = "fatal: bad revision 'gone'\r\n";
        assert_eq!(drawn(error, error.len()), error);
    }
}

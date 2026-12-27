//! The characters that a cell of the graph is drawn with.

/// Which characters the graph is drawn with.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Symbols {
    /// Box drawing characters, which every font has. They can't show how the lines that meet in a
    /// cell go on.
    #[default]
    BoxDrawing,
    /// The branch drawing symbols, U+F5D0 to U+F60D, which kitty introduced for graphs of git
    /// commits. They show every way for lines to meet, but few terminals draw them.
    BranchDrawing,
}

/// How a line that touches the top or bottom of a cell goes on in it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Course {
    /// To the opposite side, or into the commit.
    Straight,
    Left,
    Right,
}

impl Course {
    /// That of a line at cell `from` which goes to cell `to`.
    pub(crate) fn towards(from: usize, to: usize) -> Self {
        match to.cmp(&from) {
            std::cmp::Ordering::Less => Self::Left,
            std::cmp::Ordering::Equal => Self::Straight,
            std::cmp::Ordering::Greater => Self::Right,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CellType {
    Connection,
    Commit,
    Merge,
}

/// The lines in a cell.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Lines {
    /// Those that touch its top and its bottom.
    pub up: Option<Course>,
    pub down: Option<Course>,
    /// Whether any touch its left and its right.
    pub left: bool,
    pub right: bool,
    /// Whether one runs through from the left to the right.
    pub across: bool,
    /// Whether that one is drawn over the line down that it crosses.
    pub across_on_top: bool,
}

impl Symbols {
    /// The two characters of a cell.
    pub(crate) fn characters(
        self,
        cell_type: CellType,
        lines: Lines,
    ) -> (&'static str, &'static str) {
        match self {
            Self::BoxDrawing => {
                let (first, second) = box_drawing(lines);
                match cell_type {
                    CellType::Connection => (first, second),
                    CellType::Commit => ("○", second),
                    CellType::Merge => ("◎", second),
                }
            }
            Self::BranchDrawing => {
                let first = match cell_type {
                    CellType::Connection => branch_drawing(lines),
                    CellType::Commit => branch_drawing_commit(lines).0,
                    CellType::Merge => branch_drawing_commit(lines).1,
                };
                (first, if lines.right { ACROSS } else { " " })
            }
        }
    }
}

fn box_drawing(lines: Lines) -> (&'static str, &'static str) {
    let (up, down) = (lines.up.is_some(), lines.down.is_some());
    match (up, down, lines.left, lines.right) {
        (true, true, _, true) => ("│", "─"),
        (true, true, _, false) => ("│", " "),
        (true, false, true, true) => ("┴", "─"),
        (true, false, true, false) => ("╯", " "),
        (true, false, false, true) => ("╰", "─"),
        (true, false, false, false) => ("╵", " "),
        (false, true, true, true) => ("┬", "─"),
        (false, true, true, false) => ("╮", " "),
        (false, true, false, true) => ("╭", "─"),
        (false, true, false, false) => ("╷", " "),
        (false, false, true, true) => ("─", "─"),
        (false, false, true, false) => ("─", " "),
        (false, false, false, true) => ("╶", "─"),
        (false, false, false, false) => (" ", " "),
    }
}

const ACROSS: &str = "\u{f5d0}";

fn branch_drawing(lines: Lines) -> &'static str {
    use Course::{Left, Right, Straight};
    if lines.across_on_top {
        return ACROSS;
    }
    match (lines.up, lines.down, lines.across) {
        (None, None, false) => " ",
        (None, None, true) => ACROSS,
        // A line across behind one down only shows in the cells beside it.
        (Some(Straight), Some(Straight), _) => "\u{f5d1}",
        (Some(Left), None, false) => "\u{f5d9}",
        (Some(Right), None, false) => "\u{f5d8}",
        (None, Some(Left), false) => "\u{f5d7}",
        (None, Some(Right), false) => "\u{f5d6}",
        (Some(Left), None, true) => "\u{f5e3}",
        (Some(Right), None, true) => "\u{f5e4}",
        (None, Some(Left), true) => "\u{f5e0}",
        (None, Some(Right), true) => "\u{f5e1}",
        (Some(Left), Some(Left), false) => "\u{f5df}",
        (Some(Right), Some(Right), false) => "\u{f5dc}",
        (Some(Left), Some(Left), true) => "\u{f5e8}",
        (Some(Right), Some(Right), true) => "\u{f5e9}",
        (Some(Left), Some(Right), true) => "\u{f5ec}",
        (Some(Right), Some(Left), true) => "\u{f5ed}",
        // There is no symbol for what the layout never makes, such as half of a line down.
        _ => box_drawing(lines).0,
    }
}

/// The symbols of a commit and of a merge, hollow and filled, which join up with the lines at the
/// sides of their cell.
fn branch_drawing_commit(lines: Lines) -> (&'static str, &'static str) {
    match (
        lines.up.is_some(),
        lines.down.is_some(),
        lines.left,
        lines.right,
    ) {
        (false, false, false, false) => ("\u{f5ef}", "\u{f5ee}"),
        (false, false, false, true) => ("\u{f5f1}", "\u{f5f0}"),
        (false, false, true, false) => ("\u{f5f3}", "\u{f5f2}"),
        (false, false, true, true) => ("\u{f5f5}", "\u{f5f4}"),
        (false, true, false, false) => ("\u{f5f7}", "\u{f5f6}"),
        (true, false, false, false) => ("\u{f5f9}", "\u{f5f8}"),
        (true, true, false, false) => ("\u{f5fb}", "\u{f5fa}"),
        (false, true, false, true) => ("\u{f5fd}", "\u{f5fc}"),
        (false, true, true, false) => ("\u{f5ff}", "\u{f5fe}"),
        (true, false, false, true) => ("\u{f601}", "\u{f600}"),
        (true, false, true, false) => ("\u{f603}", "\u{f602}"),
        (true, true, false, true) => ("\u{f605}", "\u{f604}"),
        (true, true, true, false) => ("\u{f607}", "\u{f606}"),
        (false, true, true, true) => ("\u{f609}", "\u{f608}"),
        (true, false, true, true) => ("\u{f60b}", "\u{f60a}"),
        (true, true, true, true) => ("\u{f60d}", "\u{f60c}"),
    }
}

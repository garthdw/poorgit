//! What the terminal that poorgit runs in can draw.

use std::io::{IsTerminal as _, Result, stdin, stdout};
use std::time::Duration;

use crossterm::terminal::{disable_raw_mode, enable_raw_mode};
use poorgit_config::CommitGraphStyle;
use poorgit_graph::Symbols;
use poorgit_platform::terminal::ask;

/// Asks for the terminal's name and version (XTVERSION), then for its attributes (DA1). Every
/// terminal answers the second, so one that doesn't know the first needn't be waited for.
const NAME_QUERY: &str = "\x1b[>0q\x1b[c";

/// The terminals that draw the branch drawing symbols themselves, whatever the font, and the first
/// version of each that draws them all, as lazygit has them.
const DRAW_BRANCH_SYMBOLS: [(&str, [u32; 3]); 3] = [
    ("kitty", [0, 36, 2]),
    ("ghostty", [1, 0, 0]),
    ("rex", [0, 0, 0]),
];

/// The symbols `style` has the graph drawn with. It may ask the terminal, unless that `answers` no
/// queries, so nothing else may be reading stdin yet.
pub fn graph_symbols(style: CommitGraphStyle, answers: bool) -> Symbols {
    let detailed = match style {
        CommitGraphStyle::Classic => false,
        CommitGraphStyle::Detailed => true,
        // One that can't be asked gets what every terminal can draw.
        CommitGraphStyle::Auto => {
            answers
                && ask_name().is_ok_and(|answer| {
                    name_and_version(&answer)
                        .is_some_and(|(name, version)| draws_branch_symbols(name, version))
                })
        }
    };
    if detailed {
        Symbols::BranchDrawing
    } else {
        Symbols::BoxDrawing
    }
}

fn ask_name() -> Result<String> {
    if !stdin().is_terminal() || !stdout().is_terminal() {
        return Ok(String::new());
    }
    enable_raw_mode()?;
    let answer = ask(NAME_QUERY, Duration::from_secs(1), has_attributes);
    disable_raw_mode()?;
    Ok(String::from_utf8_lossy(&answer?).into_owned())
}

/// Whether `answer` has the whole of the terminal's attributes, `ESC [ ? 62 ; 22 c`.
fn has_attributes(answer: &[u8]) -> bool {
    String::from_utf8_lossy(answer)
        .split("\x1b[?")
        .skip(1)
        .any(|rest| {
            rest.trim_start_matches(|character: char| {
                character.is_ascii_digit() || character == ';'
            })
            .starts_with('c')
        })
}

/// Those in an answer such as `ESC P > | ghostty 1.2.0 ESC \`, or `kitty(0.36.2)` for the text.
fn name_and_version(answer: &str) -> Option<(&str, &str)> {
    let (_, answer) = answer.split_once("\x1bP>|")?;
    let (text, _) = answer.split_once("\x1b\\")?;
    let (name, version) = text.split_once(['(', ' '])?;
    Some((name, version.trim_end_matches(')')))
}

fn draws_branch_symbols(name: &str, version: &str) -> bool {
    // The numbers that its parts start with: 1, 3 and 0 for `1.3.0-dev+abc`.
    let version: Vec<u32> = version
        .split('.')
        .map_while(|part| {
            let digits = part.find(|character: char| !character.is_ascii_digit());
            part.get(..digits.unwrap_or(part.len()))?.parse().ok()
        })
        .collect();
    DRAW_BRANCH_SYMBOLS
        .iter()
        .any(|(known, first)| known.eq_ignore_ascii_case(name) && version.as_slice() >= first)
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn knows_the_terminals_that_draw_branch_symbols() {
        for (text, expected) in [
            ("kitty(0.36.1)", false),
            ("kitty(0.36.2)", true),
            ("kitty(0.44.0)", true),
            ("ghostty 0.9.0", false),
            ("ghostty 1.0.0", true),
            ("ghostty 1.3.0-main+0123abcd", true),
            ("rex 0.1.0-snapshot.1234", true),
            ("rex 1.0.1", true),
            ("WezTerm 20250601-070707-abcdef", false),
            ("tmux 3.5a", false),
            ("iTerm2 3.6.4", false),
            ("kitty()", false),
            ("kitty", false),
            ("", false),
        ] {
            let answer = format!("\x1bP>|{text}\x1b\\\x1b[?62;22c");
            let draws = name_and_version(&answer)
                .is_some_and(|(name, version)| draws_branch_symbols(name, version));
            assert_eq!(draws, expected, "{text:?}");
        }
        assert_eq!(name_and_version("\x1b[?62;22c"), None);
    }

    #[test]
    fn waits_for_the_whole_answer() {
        let answer = b"\x1bP>|ghostty 1.2.0-c\x1b\\\x1b[?62;22;52c";
        for end in 0..answer.len() {
            assert!(!has_attributes(&answer[..end]), "{end} bytes");
        }
        assert!(has_attributes(answer));
    }
}

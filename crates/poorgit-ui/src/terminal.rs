//! What the terminal that poorgit runs in can draw.

use std::io::{IsTerminal as _, Result, stdin, stdout};
use std::time::Duration;

use crossterm::terminal::{disable_raw_mode, enable_raw_mode};
use poorgit_config::CommitGraphStyle;
use poorgit_graph::Symbols;
use poorgit_platform::terminal::ask;

/// Asks for the terminal's attributes (DA1). Every terminal answers it, so one that doesn't know the
/// query before it needn't be waited for.
const ATTRIBUTES_QUERY: &str = "\x1b[c";

/// Asks for the terminal's name and version (XTVERSION).
const NAME_QUERY: &str = "\x1b[>0q";

/// Asks whether the terminal has the Glyph Protocol, which it must have said before it is asked
/// anything else in it: <https://github.com/raphamorim/rio/blob/main/specs/glyph-protocol.md>.
const GLYPH_PROTOCOL_QUERY: &str = "\x1b_25a1;s\x1b\\";

/// The first and last of the branch drawing symbols.
const BRANCH_SYMBOLS: [char; 2] = ['\u{F5D0}', '\u{F60D}'];

/// The terminals that draw the branch drawing symbols themselves but have versions that can't say
/// so, and the first version of each that draws them all, as lazygit has them. kitty got the Glyph
/// Protocol after 0.51.1, and Ghostty answers only for glyphs that programs registered.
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
            answers && in_raw_mode(|| draws_branch_symbols(ask_terminal)).unwrap_or(false)
        }
    };
    if detailed {
        Symbols::BranchDrawing
    } else {
        Symbols::BoxDrawing
    }
}

/// What `ask` finds out, or false without a terminal to ask.
fn in_raw_mode(ask: impl FnOnce() -> Result<bool>) -> Result<bool> {
    if !stdin().is_terminal() || !stdout().is_terminal() {
        return Ok(false);
    }
    enable_raw_mode()?;
    let answer = ask();
    disable_raw_mode()?;
    answer
}

fn ask_terminal(query: &str) -> Result<String> {
    let query = format!("{query}{ATTRIBUTES_QUERY}");
    let answer = ask(&query, Duration::from_secs(1), has_attributes)?;
    Ok(String::from_utf8_lossy(&answer).into_owned())
}

/// Whether the terminal that answers `ask` draws the branch drawing symbols.
fn draws_branch_symbols(mut ask: impl FnMut(&str) -> Result<String>) -> Result<bool> {
    let answer = ask(NAME_QUERY)?;
    let Some((name, version)) = name_and_version(&answer) else {
        return Ok(false);
    };
    if is_known_to_draw_branch_symbols(name, version) {
        return Ok(true);
    }
    // tmux takes any APC sequence for a title of its pane.
    if name.eq_ignore_ascii_case("tmux") || !ask(GLYPH_PROTOCOL_QUERY)?.contains("\x1b_25a1;s") {
        return Ok(false);
    }
    let query =
        BRANCH_SYMBOLS.map(|symbol| format!("\x1b_25a1;q;cp={:x}\x1b\\", u32::from(symbol)));
    let answer = ask(&query.concat())?;
    Ok(BRANCH_SYMBOLS
        .iter()
        .all(|&symbol| has_glyph(&answer, symbol)))
}

/// Whether the terminal says that it can draw `character`, as in
/// `ESC _ 25a1;q;cp=f5d0;status=system ESC \`.
fn has_glyph(answer: &str, character: char) -> bool {
    answer
        .split_once(&format!(
            "\x1b_25a1;q;cp={:x};status=",
            u32::from(character)
        ))
        .and_then(|(_, answer)| answer.split_once("\x1b\\"))
        .is_some_and(|(sources, _)| sources.split([',', ';']).any(|source| source == "system"))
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

fn is_known_to_draw_branch_symbols(name: &str, version: &str) -> bool {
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
                .is_some_and(|(name, version)| is_known_to_draw_branch_symbols(name, version));
            assert_eq!(draws, expected, "{text:?}");
        }
        assert_eq!(name_and_version("\x1b[?62;22c"), None);
    }

    /// Whether a terminal draws them that gives these answers, and none to any other query.
    fn draws(answers: &[(&str, &str)]) -> Result<bool> {
        draws_branch_symbols(|query| {
            let answer = answers.iter().find(|(asked, _)| *asked == query);
            Ok(format!(
                "{}\x1b[?62;22c",
                answer.map_or("", |(_, answer)| answer)
            ))
        })
    }

    const SYMBOLS_QUERY: &str = "\x1b_25a1;q;cp=f5d0\x1b\\\x1b_25a1;q;cp=f60d\x1b\\";

    #[test]
    fn asks_a_terminal_it_does_not_know_whether_it_draws_branch_symbols() -> Result<()> {
        let name = (NAME_QUERY, "\x1bP>|benches 0.7.0\x1b\\");
        let support = (GLYPH_PROTOCOL_QUERY, "\x1b_25a1;s;fmt=vg,glyf\x1b\\");
        for (first, last, expected) in [
            ("status=system", "status=system", true),
            ("status=system,glossary", "status=system", true),
            ("status=system", "status=", false),
            ("status=glossary", "status=glossary", false),
            ("reason=unknown", "reason=unknown", false),
        ] {
            let answer =
                format!("\x1b_25a1;q;cp=f5d0;{first}\x1b\\\x1b_25a1;q;cp=f60d;{last}\x1b\\");
            let answers = [name, support, (SYMBOLS_QUERY, answer.as_str())];
            assert_eq!(draws(&answers)?, expected, "{first} and {last}");
        }
        assert!(!draws(&[name, support])?);
        assert!(!draws(&[name])?);
        assert!(!draws(&[])?);
        Ok(())
    }

    #[test]
    fn asks_about_glyphs_only_a_terminal_that_will_not_show_the_question() -> Result<()> {
        for (name, expected) in [
            ("\x1bP>|tmux 3.5a\x1b\\", vec![NAME_QUERY]),
            ("", vec![NAME_QUERY]),
            ("\x1bP>|ghostty 1.2.0\x1b\\", vec![NAME_QUERY]),
            (
                "\x1bP>|WezTerm 2025\x1b\\",
                vec![NAME_QUERY, GLYPH_PROTOCOL_QUERY],
            ),
        ] {
            let mut asked = Vec::new();
            draws_branch_symbols(|query| {
                asked.push(query.to_owned());
                Ok(if query == NAME_QUERY { name } else { "" }.to_owned())
            })?;
            assert_eq!(asked, expected, "{name:?}");
        }
        Ok(())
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

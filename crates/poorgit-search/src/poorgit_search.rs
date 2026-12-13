use std::cmp::Reverse;
use std::ops::Range;

/// Text to find, whose case matters only if it has a capital, as lazygit's `CaseAwareContains`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Needle {
    text: String,
    case_sensitive: bool,
}

impl Needle {
    pub fn new(text: &str) -> Self {
        let case_sensitive = text.contains(|c: char| c.is_ascii_uppercase());
        Self {
            text: if case_sensitive {
                text.into()
            } else {
                lowercase(text)
            },
            case_sensitive,
        }
    }

    pub fn is_in(&self, text: &str) -> bool {
        if self.case_sensitive {
            text.contains(&self.text)
        } else {
            lowercase(text).contains(&self.text)
        }
    }

    /// Where the bytes of each occurrence in `text` are.
    pub fn occurrences(&self, text: &str) -> Vec<Range<usize>> {
        let found = |text: &str| -> Vec<Range<usize>> {
            text.match_indices(&self.text)
                .map(|(at, found)| at..at + found.len())
                .filter(|found| !found.is_empty())
                .collect()
        };
        if self.case_sensitive {
            return found(text);
        }
        let lowered = lowercase(text);
        if text.is_ascii() {
            return found(&lowered);
        }
        // A letter may take more or fewer bytes in lower case.
        let mut letters = Vec::with_capacity(lowered.len());
        for (at, letter) in text.char_indices() {
            let bytes: usize = letter.to_lowercase().map(char::len_utf8).sum();
            letters.extend(std::iter::repeat_n(at..at + letter.len_utf8(), bytes));
        }
        found(&lowered)
            .into_iter()
            .filter_map(|found| {
                Some(letters.get(found.start)?.start..letters.get(found.end - 1)?.end)
            })
            .collect()
    }
}

/// Each letter in lower case by itself, where `str::to_lowercase` looks at those around a sigma.
fn lowercase(text: &str) -> String {
    if text.is_ascii() {
        text.to_ascii_lowercase()
    } else {
        text.chars().flat_map(char::to_lowercase).collect()
    }
}

/// What a list is filtered by.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Filter {
    pub text: String,
    /// `gui.filterMode: fuzzy`.
    pub fuzzy: bool,
}

impl Filter {
    /// The indices of the `items` that match, the best first if `fuzzy`.
    pub fn matches(&self, items: impl Iterator<Item = String>) -> Vec<usize> {
        if self.fuzzy {
            let pattern: Vec<char> = self.text.chars().collect();
            let mut scores: Vec<(usize, isize)> = items
                .enumerate()
                .filter_map(|(index, item)| Some((index, fuzzy_score(&pattern, &item)?)))
                .collect();
            scores.sort_by_key(|(_, score)| Reverse(*score));
            return scores.into_iter().map(|(index, _)| index).collect();
        }
        let words: Vec<Needle> = self.text.split_whitespace().map(Needle::new).collect();
        items
            .enumerate()
            .filter(|(_, item)| words.iter().all(|word| word.is_in(item)))
            .map(|(index, _)| index)
            .collect()
    }
}

/// How well `text` has the letters of `pattern` in order, if it does, as `sahilm/fuzzy` scores it
/// for lazygit.
fn fuzzy_score(pattern: &[char], text: &str) -> Option<isize> {
    let same = |a: char, b: char| a == b || a.to_lowercase().eq(b.to_lowercase());
    let mut pattern = pattern.iter().copied().peekable();
    let mut wanted = pattern.next();
    let mut letters = text.char_indices().peekable();
    let mut matched = 0;
    let mut score = 0;
    let mut best = None;
    let mut adjacent_bonus = 0;
    let mut last_match = None;
    let mut previous: Option<(usize, char)> = None;
    while let Some((at, letter)) = letters.next() {
        if wanted.is_some_and(|wanted| same(letter, wanted)) {
            let mut bonus = match previous {
                None => 10,
                Some((_, previous)) => {
                    let camel_case = previous.is_lowercase() && letter.is_uppercase();
                    let separated = "/-_ .\\".contains(previous);
                    20 * (isize::from(camel_case) + isize::from(separated))
                }
            };
            if last_match.is_some() && last_match == previous.map(|(at, _)| at) {
                let adjacent = adjacent_bonus * 2 + 5;
                adjacent_bonus += adjacent;
                bonus += adjacent;
            }
            if best.is_none_or(|(best, _)| bonus > best) {
                best = Some((bonus, at));
            }
        }
        // The best place for a letter is known once the next letter comes up.
        let settled = match letters.peek() {
            Some((_, next)) => pattern.peek().is_some_and(|wanted| same(*next, *wanted)),
            None => true,
        };
        if settled && let Some((bonus, at)) = best.take() {
            if last_match.is_none() {
                score -= at.saturating_mul(5).min(15) as isize;
            }
            score += bonus;
            last_match = Some(at);
            matched += 1;
            wanted = pattern.next();
        }
        previous = Some((at, letter));
    }
    wanted
        .is_none()
        .then(|| score + matched - text.len() as isize)
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    #[test]
    fn finds_text_whatever_its_case_unless_it_has_a_capital() {
        let found = |needle: &str, text: &'static str| -> Vec<&'static str> {
            let needle = Needle::new(needle);
            let found = needle.occurrences(text);
            assert_eq!(needle.is_in(text), !found.is_empty());
            found.into_iter().map(|found| &text[found]).collect()
        };
        assert_eq!(found("ab", "ab aB xAB"), ["ab", "aB", "AB"]);
        assert_eq!(found("aB", "ab aB xAB"), ["aB"]);
        assert_eq!(found("é", "É → é"), ["É", "é"]);
        // It is one byte longer in lower case.
        assert_eq!(found("b", "ȺB"), ["B"]);
        assert_eq!(found("c", "ab"), [""; 0]);
    }

    fn filtered<'a>(text: &str, fuzzy: bool, items: &[&'a str]) -> Vec<&'a str> {
        let filter = Filter {
            text: text.into(),
            fuzzy,
        };
        filter
            .matches(items.iter().map(ToString::to_string))
            .into_iter()
            .map(|index| items[index])
            .collect()
    }

    #[test]
    fn filters_by_every_word() {
        let items = ["src/Main.rs", "src/lib.rs", "main.c"];
        let substring = |text| filtered(text, false, &items);
        assert_eq!(substring("main"), ["src/Main.rs", "main.c"]);
        assert_eq!(substring("rs main"), ["src/Main.rs"]);
        assert_eq!(substring("Main"), ["src/Main.rs"]);
        assert_eq!(substring("mn"), [""; 0]);
    }

    /// From lazygit's `filter_fuzzy` and `TestFilterStrings`.
    #[test]
    fn filters_by_letters_in_order() {
        let branches = ["this-is-my-branch", "other-branch"];
        assert_eq!(filtered("timb", true, &branches), ["this-is-my-branch"]);
        assert_eq!(
            filtered("brnch", true, &branches),
            ["other-branch", "this-is-my-branch"],
            "the best first"
        );
        let items = [
            "my_branch",
            "mybranch",
            "branch",
            "this is my branch",
            "my_b",
        ];
        assert_eq!(
            filtered("mybranch", true, &items),
            ["mybranch", "my_branch", "this is my branch"]
        );
    }
}

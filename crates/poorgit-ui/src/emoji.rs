//! Emoji codes such as `:rocket:` shown as their emoji, as lazygit's `git.parseEmoji` does with
//! kyokomi/emoji's `Sprint`, looking codes up among GitHub's shortcodes.

/// `text` with each known `:code:` as its emoji and a space, and each `:flag-xx:` as that
/// country's flag. A code ends at the next colon; whitespace before one leaves it as typed, as
/// does a code that isn't known.
pub fn emojize(text: &str) -> String {
    let mut emojized = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find(':') {
        emojized.push_str(&rest[..start]);
        let code = &rest[start..];
        let body = &code[1..];
        let Some(end) = body.find(|character: char| character == ':' || character.is_whitespace())
        else {
            rest = code;
            break;
        };
        let after = &body[end..];
        // A second colon straight after the first starts the code instead.
        if end == 0 {
            emojized.push(':');
            rest = body;
        } else if let Some(after_code) = after.strip_prefix(':') {
            emojized.push_str(&emoji(&body[..end]).unwrap_or_else(|| code[..end + 2].to_owned()));
            rest = after_code;
        } else {
            let space = after.chars().next().map_or(0, char::len_utf8);
            emojized.push_str(&code[..1 + end + space]);
            rest = &after[space..];
        }
    }
    emojized.push_str(rest);
    emojized
}

/// The emoji, and the space kyokomi/emoji pads one with, for shortcode `name`, or a flag for
/// `flag-` and a two-letter country code.
fn emoji(name: &str) -> Option<String> {
    if let Some(country) = name.strip_prefix("flag-")
        && country.len() == 2
        && country.bytes().all(|byte| byte.is_ascii_lowercase())
    {
        return Some(
            country
                .bytes()
                .filter_map(|letter| char::from_u32(0x1F1E6 + u32::from(letter - b'a')))
                .collect(),
        );
    }
    emojis::get_by_shortcode(name).map(|emoji| format!("{} ", emoji.as_str()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    #[test]
    fn shows_emoji_codes_as_kyokomi_emoji_does() {
        for (text, emojized) in [
            ("A :smile: a day", "A 😄  a day"),
            (":beer: test", "🍺  test"),
            (":+1:", "👍 "),
            (":flag-us:", "🇺🇸"),
            ("::smile:", ":😄 "),
            ("A :smile and another: :smile:", "A :smile and another: 😄 "),
            (
                "not a :code_poorgit_knows: here",
                "not a :code_poorgit_knows: here",
            ),
            ("time 10:30", "time 10:30"),
            ("trailing :", "trailing :"),
            ("ends :rocket", "ends :rocket"),
        ] {
            assert_eq!(emojize(text), emojized, "{text}");
        }
    }
}

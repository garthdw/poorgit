use ratatui::style::{Color, Modifier, Style};
use serde::Deserialize;

/// lazygit's `gui.theme`, for the parts poorgit draws. Each setting is a list of colours and
/// attributes, such as `[green, bold]` or `["#5ef1ff"]`; one that is left out takes cyberdream's.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ThemeConfig {
    pub active_border_color: Option<Vec<String>>,
    pub inactive_border_color: Option<Vec<String>>,
    pub searching_active_border_color: Option<Vec<String>>,
    pub options_text_color: Option<Vec<String>>,
    pub selected_line_bg_color: Option<Vec<String>>,
    pub inactive_view_selected_line_bg_color: Option<Vec<String>>,
    pub unstaged_changes_color: Option<Vec<String>>,
    pub default_fg_color: Option<Vec<String>>,
    pub cherry_picked_commit_bg_color: Option<Vec<String>>,
    pub cherry_picked_commit_fg_color: Option<Vec<String>>,
    pub branch_color_patterns: ColorPatterns,
}

/// lazygit's `branchColorPatterns`: regex patterns and the colour, a name or `#rrggbb`, that a
/// branch name matching each takes, in the order written, the first match winning.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ColorPatterns(pub Vec<(String, String)>);

impl ColorPatterns {
    /// Each pattern with the style its colour gives text, as lazygit's `CustomColorStyle`.
    pub fn styles(&self) -> impl Iterator<Item = (&str, Style)> {
        self.0.iter().map(|(pattern, value)| {
            let style = color(value).map_or_else(Style::new, |color| Style::new().fg(color));
            (pattern.as_str(), style)
        })
    }
}

impl<'de> Deserialize<'de> for ColorPatterns {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Patterns;
        impl<'de> serde::de::Visitor<'de> for Patterns {
            type Value = ColorPatterns;

            fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
                formatter.write_str("a map of regex patterns to colours")
            }

            // A map, read in the order written, which a `HashMap` would lose.
            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<ColorPatterns, A::Error> {
                let mut patterns = Vec::new();
                while let Some(entry) = map.next_entry()? {
                    patterns.push(entry);
                }
                Ok(ColorPatterns(patterns))
            }
        }
        deserializer.deserialize_map(Patterns)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Background {
    Dark,
    Light,
}

impl Background {
    /// Asks the terminal for its background colour. It must run before the UI reads stdin, or the
    /// two race for the answer. A terminal that doesn't answer is taken to be dark.
    pub fn detect() -> Self {
        match terminal_colorsaurus::theme_mode(Default::default()) {
            Ok(terminal_colorsaurus::ThemeMode::Light) => Background::Light,
            Ok(terminal_colorsaurus::ThemeMode::Dark) | Err(_) => Background::Dark,
        }
    }
}

/// cyberdream's colours, from its `lua/cyberdream/colors.lua`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Palette {
    pub green: Color,
    pub yellow: Color,
    pub red: Color,
    pub magenta: Color,
    pub cyan: Color,
    pub blue: Color,
    /// The foreground, for what lazygit draws in bright white.
    pub fg: Color,
}

impl Palette {
    pub fn cyberdream(background: Background) -> Self {
        match background {
            Background::Dark => Self {
                green: Color::from_u32(0x5eff6c),
                yellow: Color::from_u32(0xf1ff5e),
                red: Color::from_u32(0xff6e5e),
                magenta: Color::from_u32(0xff5ef1),
                cyan: Color::from_u32(0x5ef1ff),
                blue: Color::from_u32(0x5ea1ff),
                fg: Color::from_u32(0xffffff),
            },
            Background::Light => Self {
                green: Color::from_u32(0x008b0c),
                yellow: Color::from_u32(0x997b00),
                red: Color::from_u32(0xd11500),
                magenta: Color::from_u32(0xd100bf),
                cyan: Color::from_u32(0x008c99),
                blue: Color::from_u32(0x0057d1),
                fg: Color::from_u32(0x16181a),
            },
        }
    }
}

/// The styles poorgit draws with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Theme {
    pub active_border: Style,
    pub inactive_border: Style,
    /// The focused view's border while it is filtered or searched.
    pub searching_border: Style,
    pub options_text: Style,
    pub selected_line: Style,
    pub inactive_selected_line: Style,
    pub unstaged_changes: Style,
    pub default_text: Style,
    /// A copied commit's hash, until it is pasted.
    pub cherry_picked_commit: Style,
    /// For what lazygit colours with fixed terminal colours, such as staged files' green.
    pub palette: Palette,
}

impl Theme {
    pub fn new(config: &ThemeConfig, background: Background) -> Self {
        let cyberdream = cyberdream_lazygit_theme(background);
        let pick = |set: &Option<Vec<String>>, default: &[&str]| -> Vec<String> {
            set.clone()
                .unwrap_or_else(|| default.iter().map(ToString::to_string).collect())
        };
        let fg = |set, default| text_style(&pick(set, default), false);
        let bg = |set, default| text_style(&pick(set, default), true);
        Self {
            active_border: fg(&config.active_border_color, cyberdream.active_border),
            inactive_border: fg(&config.inactive_border_color, cyberdream.inactive_border),
            searching_border: fg(
                &config.searching_active_border_color,
                cyberdream.searching_border,
            ),
            options_text: fg(&config.options_text_color, cyberdream.options_text),
            selected_line: bg(&config.selected_line_bg_color, cyberdream.selected_line_bg),
            inactive_selected_line: bg(&config.inactive_view_selected_line_bg_color, &["bold"]),
            unstaged_changes: fg(&config.unstaged_changes_color, cyberdream.unstaged_changes),
            default_text: fg(&config.default_fg_color, cyberdream.default_fg),
            cherry_picked_commit: bg(&config.cherry_picked_commit_bg_color, &["cyan"])
                .patch(fg(&config.cherry_picked_commit_fg_color, &["blue"])),
            palette: Palette::cyberdream(background),
        }
    }
}

/// cyberdream's own lazygit theme, from its `extras/lazygit/cyberdream.yml` and
/// `cyberdream-light.yml`.
struct CyberdreamLazygitTheme {
    active_border: &'static [&'static str],
    inactive_border: &'static [&'static str],
    searching_border: &'static [&'static str],
    options_text: &'static [&'static str],
    selected_line_bg: &'static [&'static str],
    unstaged_changes: &'static [&'static str],
    default_fg: &'static [&'static str],
}

/// cyberdream's comment grey, for the options bar on either background: its lazygit theme's
/// options colour is too faint to read, at under 2.3:1 against the background.
const OPTIONS_TEXT: &[&str] = &["#7b8496"];

fn cyberdream_lazygit_theme(background: Background) -> CyberdreamLazygitTheme {
    match background {
        Background::Dark => CyberdreamLazygitTheme {
            active_border: &["#5ef1ff"],
            inactive_border: &["#7b8496"],
            searching_border: &["#ff5ef1"],
            options_text: OPTIONS_TEXT,
            selected_line_bg: &["#3c4048"],
            unstaged_changes: &["#ffbd5e"],
            default_fg: &["#ffffff"],
        },
        Background::Light => CyberdreamLazygitTheme {
            active_border: &["#008c99"],
            inactive_border: &["#7b8496"],
            searching_border: &["#d100bf"],
            options_text: OPTIONS_TEXT,
            selected_line_bg: &["#acacac"],
            unstaged_changes: &["#d17c00"],
            default_fg: &["#16181a"],
        },
    }
}

/// A theme setting's style, as lazygit's `GetTextStyle` reads it: attributes, colour names and
/// `#rrggbb`, with anything else ignored. A colour is the background's when `background` is set.
fn text_style(values: &[String], background: bool) -> Style {
    let mut style = Style::new();
    for value in values {
        let modifier = match value.as_str() {
            "bold" => Some(Modifier::BOLD),
            "dim" => Some(Modifier::DIM),
            "reverse" => Some(Modifier::REVERSED),
            "underline" => Some(Modifier::UNDERLINED),
            "strikethrough" => Some(Modifier::CROSSED_OUT),
            _ => None,
        };
        if let Some(modifier) = modifier {
            style = style.add_modifier(modifier);
        } else if let Some(color) = color(value) {
            style = if background {
                style.bg(color)
            } else {
                style.fg(color)
            };
        }
    }
    style
}

fn color(value: &str) -> Option<Color> {
    let named = match value {
        "default" => Color::Reset,
        "black" => Color::Black,
        "red" => Color::Red,
        "green" => Color::Green,
        "yellow" => Color::Yellow,
        "blue" => Color::Blue,
        "magenta" => Color::Magenta,
        "cyan" => Color::Cyan,
        "white" => Color::White,
        _ => {
            let hex = value.strip_prefix('#').filter(|hex| hex.len() == 6)?;
            return u32::from_str_radix(hex, 16).ok().map(Color::from_u32);
        }
    };
    Some(named)
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    fn values(values: &[&str]) -> Vec<String> {
        values.iter().map(ToString::to_string).collect()
    }

    #[test]
    fn reads_lazygits_colours_and_attributes() {
        assert_eq!(
            text_style(&values(&["green", "bold"]), false),
            Style::new().fg(Color::Green).add_modifier(Modifier::BOLD)
        );
        assert_eq!(
            text_style(&values(&["#5ef1ff"]), true),
            Style::new().bg(Color::Rgb(0x5e, 0xf1, 0xff))
        );
        assert_eq!(
            text_style(&values(&["default"]), false),
            Style::new().fg(Color::Reset)
        );
        assert_eq!(
            text_style(&values(&["chartreuse", "#12345", "reverse"]), false),
            Style::new().add_modifier(Modifier::REVERSED),
            "lazygit ignores what it can't read"
        );
    }

    #[test]
    fn defaults_to_cyberdreams_lazygit_theme() {
        let dark = Theme::new(&ThemeConfig::default(), Background::Dark);
        assert_eq!(
            dark.active_border,
            Style::new().fg(Color::Rgb(0x5e, 0xf1, 0xff))
        );
        assert_eq!(
            dark.selected_line,
            Style::new().bg(Color::Rgb(0x3c, 0x40, 0x48))
        );
        assert_eq!(
            dark.inactive_selected_line,
            Style::new().add_modifier(Modifier::BOLD)
        );
        let light = Theme::new(&ThemeConfig::default(), Background::Light);
        assert_eq!(
            light.active_border,
            Style::new().fg(Color::Rgb(0x00, 0x8c, 0x99))
        );
        assert_eq!(light.palette.green, Color::Rgb(0x00, 0x8b, 0x0c));
    }

    #[test]
    fn writes_the_options_in_cyberdreams_comment_grey() {
        for background in [Background::Dark, Background::Light] {
            let theme = Theme::new(&ThemeConfig::default(), background);
            assert_eq!(
                theme.options_text,
                Style::new().fg(Color::Rgb(0x7b, 0x84, 0x96)),
                "{background:?}"
            );
        }
    }

    #[test]
    fn overrides_what_the_config_sets() {
        let config = ThemeConfig {
            active_border_color: Some(values(&["green", "bold"])),
            ..ThemeConfig::default()
        };
        let theme = Theme::new(&config, Background::Dark);
        assert_eq!(
            theme.active_border,
            Style::new().fg(Color::Green).add_modifier(Modifier::BOLD)
        );
        assert_eq!(
            theme.inactive_border,
            Style::new().fg(Color::Rgb(0x7b, 0x84, 0x96))
        );
    }
}

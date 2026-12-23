use poorgit_config::{Background, SelectionBlend, ThemeConfig};
use ratatui::style::{Color, Modifier, Style};

/// Asks the terminal for its background colour. It must run before the UI reads stdin, or the
/// two race for the answer. A terminal that doesn't answer is taken to be dark.
pub fn detect_background() -> Background {
    match terminal_colorsaurus::theme_mode(Default::default()) {
        Ok(terminal_colorsaurus::ThemeMode::Light) => Background::Light,
        Ok(terminal_colorsaurus::ThemeMode::Dark) | Err(_) => Background::Dark,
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
    pub selected_diff_line: Style,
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
        // The defaults are cyberdream's own lazygit theme, from its
        // `extras/lazygit/cyberdream.yml` and `cyberdream-light.yml`.
        let palette = Palette::cyberdream(background);
        let (selected_line, unstaged_changes) = match background {
            Background::Dark => (0x3c4048, 0xffbd5e),
            Background::Light => (0xacacac, 0xd17c00),
        };
        let fg = |set: &Option<Vec<String>>, default: Color| {
            set.as_ref()
                .map_or(Style::new().fg(default), |set| text_style(set, false))
        };
        let bg = |set: &Option<Vec<String>>, default: Style| {
            set.as_ref().map_or(default, |set| text_style(set, true))
        };
        let selected_line = bg(
            &config.selected_line_bg_color,
            Style::new().bg(Color::from_u32(selected_line)),
        );
        Self {
            active_border: fg(&config.active_border_color, palette.cyan),
            inactive_border: fg(&config.inactive_border_color, COMMENT_GREY),
            searching_border: fg(&config.searching_active_border_color, palette.magenta),
            // cyberdream's options colour is too faint to read, at under 2.3:1 against the
            // background.
            options_text: fg(&config.options_text_color, COMMENT_GREY),
            selected_line,
            selected_diff_line: bg(&config.selected_diff_line_bg_color, selected_line),
            inactive_selected_line: bg(
                &config.inactive_view_selected_line_bg_color,
                Style::new().add_modifier(Modifier::BOLD),
            ),
            unstaged_changes: fg(
                &config.unstaged_changes_color,
                Color::from_u32(unstaged_changes),
            ),
            default_text: fg(&config.default_fg_color, palette.fg),
            cherry_picked_commit: bg(
                &config.cherry_picked_commit_bg_color,
                Style::new().bg(Color::Cyan),
            )
            .patch(fg(&config.cherry_picked_commit_fg_color, Color::Blue)),
            palette,
        }
    }
}

/// cyberdream's comment grey, the same on either background.
const COMMENT_GREY: Color = Color::from_u32(0x7b8496);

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

/// A selected cell's background: the selection's where the renderer gave it none, and otherwise
/// `blend` of the way from the renderer's to the selection's. The terminal's sixteen colours
/// depend on its palette, so they can't be mixed, and the selection's covers them.
pub fn selected_background(renderer: Color, selection: Color, blend: SelectionBlend) -> Color {
    if renderer == Color::Reset {
        return selection;
    }
    let percent = u16::from(blend.percent());
    if percent == 0 {
        return renderer;
    }
    let (Some(from), Some(to)) = (rgb(renderer), rgb(selection)) else {
        return selection;
    };
    let mix = |from: u8, to: u8| {
        let mixed = (u16::from(from) * (100 - percent) + u16::from(to) * percent + 50) / 100;
        u8::try_from(mixed).unwrap_or(u8::MAX)
    };
    Color::Rgb(
        mix(from[0], to[0]),
        mix(from[1], to[1]),
        mix(from[2], to[2]),
    )
}

/// The colour's red, green and blue, for those whose values don't depend on the terminal: true
/// colour, and the 256-colour cube and greys, at xterm's levels.
fn rgb(color: Color) -> Option<[u8; 3]> {
    match color {
        Color::Rgb(red, green, blue) => Some([red, green, blue]),
        Color::Indexed(index @ 16..=231) => {
            let level = |step: u8| if step == 0 { 0 } else { 55 + step * 40 };
            let cube = index - 16;
            Some([level(cube / 36), level(cube / 6 % 6), level(cube % 6)])
        }
        Color::Indexed(index @ 232..) => Some([8 + (index - 232) * 10; 3]),
        _ => None,
    }
}

pub fn color(value: &str) -> Option<Color> {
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
    fn blends_a_selected_cells_background() -> Result<(), String> {
        let selection = Color::Rgb(60, 64, 72);
        let half = SelectionBlend::default();
        let none = SelectionBlend::try_from(0)?;
        let cases = [
            (Color::Reset, half, selection, "no background of its own"),
            (
                Color::Rgb(0, 40, 0),
                half,
                Color::Rgb(30, 52, 36),
                "true colour",
            ),
            (Color::Rgb(0, 40, 0), none, Color::Rgb(0, 40, 0), "kept"),
            (
                Color::Indexed(22),
                half,
                Color::Rgb(30, 80, 36),
                "the cube's 0,95,0",
            ),
            (
                Color::Indexed(232),
                half,
                Color::Rgb(34, 36, 40),
                "the greys' 8",
            ),
            (Color::Indexed(2), half, selection, "the terminal's palette"),
            (Color::Green, none, Color::Green, "kept, though unmixable"),
        ];
        for (renderer, blend, expected, case) in cases {
            assert_eq!(
                selected_background(renderer, selection, blend),
                expected,
                "{case}"
            );
        }
        assert_eq!(
            selected_background(Color::Rgb(0, 40, 0), Color::Blue, half),
            Color::Blue,
            "a selection in the terminal's palette"
        );
        Ok(())
    }

    #[test]
    fn selects_diff_lines_as_other_lines_unless_set() {
        let blue = Style::new().bg(Color::Blue);
        let red = Style::new().bg(Color::Red);
        let mut config = ThemeConfig::default();
        let theme = Theme::new(&config, Background::Dark);
        assert_eq!(theme.selected_diff_line, theme.selected_line);

        config.selected_line_bg_color = Some(values(&["blue"]));
        let theme = Theme::new(&config, Background::Dark);
        assert_eq!(theme.selected_diff_line, blue);

        config.selected_diff_line_bg_color = Some(values(&["red"]));
        let theme = Theme::new(&config, Background::Dark);
        assert_eq!((theme.selected_line, theme.selected_diff_line), (blue, red));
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

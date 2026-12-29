use libghostty_vt::style;

/// How text in a row looks.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Style {
    pub fg_color: Color,
    pub bg_color: Color,
    pub underline_color: Color,
    pub bold: bool,
    pub italic: bool,
    pub faint: bool,
    pub blink: bool,
    pub inverse: bool,
    pub invisible: bool,
    pub strikethrough: bool,
    pub overline: bool,
    pub underline: Underline,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Color {
    /// The terminal's own.
    #[default]
    Default,
    /// An index into the terminal's palette.
    Palette(u8),
    Rgb {
        r: u8,
        g: u8,
        b: u8,
    },
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Underline {
    #[default]
    None,
    Single,
    Double,
    Curly,
    Dotted,
    Dashed,
}

// Functions, as a `From` between a public type and libghostty's would be part of the crate's API.
impl Style {
    pub(crate) fn from_libghostty(style: style::Style) -> Self {
        Self {
            fg_color: Color::from_libghostty(style.fg_color),
            bg_color: Color::from_libghostty(style.bg_color),
            underline_color: Color::from_libghostty(style.underline_color),
            bold: style.bold,
            italic: style.italic,
            faint: style.faint,
            blink: style.blink,
            inverse: style.inverse,
            invisible: style.invisible,
            strikethrough: style.strikethrough,
            overline: style.overline,
            underline: Underline::from_libghostty(style.underline),
        }
    }

    pub(crate) fn is_default(self) -> bool {
        self == Self::default()
    }
}

impl Color {
    fn from_libghostty(color: style::StyleColor) -> Self {
        match color {
            style::StyleColor::None => Self::Default,
            style::StyleColor::Palette(index) => Self::Palette(index.0),
            style::StyleColor::Rgb(rgb) => Self::Rgb {
                r: rgb.r,
                g: rgb.g,
                b: rgb.b,
            },
        }
    }
}

impl Underline {
    fn from_libghostty(underline: style::Underline) -> Self {
        match underline {
            style::Underline::None => Self::None,
            style::Underline::Double => Self::Double,
            style::Underline::Curly => Self::Curly,
            style::Underline::Dotted => Self::Dotted,
            style::Underline::Dashed => Self::Dashed,
            // libghostty may add kinds, which are still underlines.
            _ => Self::Single,
        }
    }
}

//! Markdown as GitHub shows it, laid out in rows for the terminal.

use std::ops::Range;
use std::rc::Rc;
use std::sync::LazyLock;

use pulldown_cmark::{
    Alignment, BlockQuoteKind, CodeBlockKind, Event, Options, Parser, Tag, TagEnd, TextMergeStream,
};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use regex::Regex;

use crate::pictures::{Fit, Pictures};
use crate::text::{expand_tabs, wrapped_lines};
use crate::theme::Theme;

/// Whether `url` is a web link safe to hand to the system link opener.
pub(crate) fn is_web_url(url: &str) -> bool {
    (url.starts_with("https://") || url.starts_with("http://"))
        && !url.chars().any(char::is_control)
}

/// Where a click leads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Link {
    Page(Rc<str>),
    /// A video attached to the text.
    Video(Rc<str>),
}

/// Whether `url` is of a file uploaded to GitHub, which its address says no more about.
fn is_attachment(url: &str) -> bool {
    static ATTACHMENT: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^https://[\w.-]+/user-attachments/assets/[\w-]+$")
            .expect("the pattern is valid")
    });
    ATTACHMENT.is_match(url)
}

/// A row of text, some of which may be links.
#[derive(Debug, Clone, Default)]
pub struct TextRow {
    pub line: Line<'static>,
    /// The columns of each link, and where it leads.
    links: Vec<(Range<usize>, Link)>,
    /// Where the images are that it has the descriptions of.
    pub images: Vec<Rc<str>>,
    /// The image it shows a part of.
    pub picture: Option<Rc<Fit>>,
}

impl From<Line<'static>> for TextRow {
    fn from(line: Line<'static>) -> Self {
        Self {
            line,
            ..Self::default()
        }
    }
}

impl TextRow {
    /// Where the link at `column` leads, if there is one.
    pub fn link_at(&self, column: usize) -> Option<&Link> {
        self.links
            .iter()
            .find(|(columns, _)| columns.contains(&column))
            .map(|(_, link)| link)
    }

    fn append(&mut self, other: Self) {
        let start = self.line.width();
        let style = other.line.style;
        let spans = other.line.spans.into_iter();
        self.line.spans.extend(spans.map(|span| Span {
            style: style.patch(span.style),
            ..span
        }));
        self.links.extend(
            other
                .links
                .into_iter()
                .map(|(columns, link)| (start + columns.start..start + columns.end, link)),
        );
        self.images.extend(other.images);
        self.picture = self.picture.take().or(other.picture);
    }
}

/// What Markdown is drawn with.
#[derive(Clone, Copy)]
pub struct Look<'a> {
    pub theme: &'a Theme,
    pub tab_width: u16,
    pub pictures: &'a Pictures,
    /// How many rows an image takes at most.
    pub picture_rows: usize,
}

/// The Markdown `text` in rows of at most `width` columns.
pub fn rows(text: &str, width: usize, look: Look) -> Vec<TextRow> {
    let options = Options::ENABLE_TABLES
        | Options::ENABLE_STRIKETHROUGH
        | Options::ENABLE_TASKLISTS
        | Options::ENABLE_GFM;
    let mut layout = Layout {
        look,
        width,
        rows: Vec::new(),
        gap: false,
        containers: Vec::new(),
        lists: Vec::new(),
        inline: Text::default(),
        formats: Vec::new(),
        verbatim: None,
        image: None,
        table: Table::default(),
    };
    for event in TextMergeStream::new(Parser::new_ext(text, options)) {
        layout.event(event);
    }
    layout.end_block();
    layout.rows
}

/// The title of a pull request in rows of at most `width` columns: GitHub formats only its code.
pub fn title_rows(title: &str, width: usize, theme: &Theme) -> Vec<TextRow> {
    let mut text = Text::default();
    let mut rest = title;
    let bold = |style: Style| Format {
        style: style.bold(),
        ..Format::default()
    };
    while let Some((before, after)) = rest.split_once('`')
        && let Some((code, after)) = after.split_once('`')
    {
        text.push(before, bold(theme.default_text));
        text.push(code, bold(theme.default_text.fg(theme.palette.cyan)));
        rest = after;
    }
    text.push(rest, bold(theme.default_text));
    text.rows(width)
}

/// The text of `spans` in rows of at most `width` columns.
pub fn span_rows(spans: &[Span], width: usize) -> Vec<TextRow> {
    let mut text = Text::default();
    for span in spans {
        let format = Format {
            style: span.style,
            ..Format::default()
        };
        text.push(&span.content, format);
    }
    text.rows(width)
}

#[derive(Debug, Clone, Default)]
struct Format {
    style: Style,
    link: Option<Link>,
    /// Where the image is that the text describes.
    image: Option<Rc<str>>,
}

/// Text in several formats.
#[derive(Debug, Default)]
struct Text {
    text: String,
    /// Where in `text` each format ends, in order.
    formats: Vec<(usize, Format)>,
}

impl Text {
    fn push(&mut self, text: &str, format: Format) {
        if !text.is_empty() {
            self.text.push_str(text);
            self.formats.push((self.text.len(), format));
        }
    }

    /// The width of its longest line.
    fn width(&self) -> usize {
        self.text
            .lines()
            .map(|line| Line::raw(line).width())
            .max()
            .unwrap_or_default()
    }

    fn rows(&self, width: usize) -> Vec<TextRow> {
        wrapped_lines(&self.text, width)
            .into_iter()
            .map(|line| self.row(line))
            .collect()
    }

    fn row(&self, line: Range<usize>) -> TextRow {
        let mut row = TextRow::default();
        let mut start = 0;
        for (end, format) in &self.formats {
            let shown = start.max(line.start)..(*end).min(line.end);
            start = *end;
            if shown.is_empty() {
                continue;
            }
            let span = Span::styled(self.text[shown].to_owned(), format.style);
            let links = format.link.iter();
            let links = links.map(|link| (0..span.width(), link.clone())).collect();
            row.append(TextRow {
                line: span.into(),
                links,
                images: format.image.iter().cloned().collect(),
                picture: None,
            });
        }
        row
    }
}

/// What the rows of a quote or list item start with.
struct Container {
    /// Of its first row, until that is laid out.
    marker: Option<Span<'static>>,
    /// Of the others.
    indent: Span<'static>,
}

/// Text that isn't laid out until all of it has been read.
enum Verbatim {
    Code { language: String, code: String },
    Html(String),
}

#[derive(Default)]
struct Table {
    alignments: Vec<Alignment>,
    /// The header is the first.
    rows: Vec<Vec<Text>>,
    /// The images in its cells, which go below it.
    pictures: Vec<Vec<TextRow>>,
}

struct Layout<'a> {
    look: Look<'a>,
    width: usize,
    rows: Vec<TextRow>,
    /// Whether an empty row goes before the next one.
    gap: bool,
    containers: Vec<Container>,
    /// The number of the next item of each list open, or none for one with bullets.
    lists: Vec<Option<u64>>,
    /// What has been read of the paragraph, heading, item or cell being read.
    inline: Text,
    /// Those of the text being read that are open, each on top of the one before.
    formats: Vec<Format>,
    verbatim: Option<Verbatim>,
    /// The description so far of the image being read, and where it is.
    image: Option<(String, String)>,
    table: Table,
}

impl Layout<'_> {
    fn event(&mut self, event: Event) {
        match event {
            Event::Start(tag) => self.start(tag),
            Event::End(tag) => self.end(tag),
            Event::Text(text) => match (&mut self.verbatim, &mut self.image) {
                (Some(Verbatim::Code { code, .. }), _) => code.push_str(&text),
                (_, Some((description, _))) => description.push_str(&text),
                _ => self.text(&text),
            },
            Event::Code(code) => match &mut self.image {
                Some((description, _)) => description.push_str(&code),
                None => {
                    let mut format = self.format();
                    format.style = format.style.fg(self.look.theme.palette.cyan);
                    self.inline.push(&code, format);
                }
            },
            // GitHub breaks the lines of a description or comment where its author did.
            Event::SoftBreak | Event::HardBreak => self.inline.push("\n", Format::default()),
            Event::Rule => {
                let rule = "─".repeat(self.inner_width());
                self.push_row(Line::styled(rule, self.look.theme.inactive_border).into());
                self.gap = true;
            }
            Event::TaskListMarker(done) => {
                if let Some(item) = self.containers.last_mut() {
                    let marker = if done { "☑ " } else { "☐ " };
                    item.marker = Some(Span::styled(marker, self.look.theme.default_text));
                }
            }
            Event::Html(html) => match &mut self.verbatim {
                Some(Verbatim::Html(block)) => block.push_str(&html),
                _ => self.html(&html),
            },
            Event::InlineHtml(html) => self.html(&html),
            // Those of extensions that aren't enabled.
            Event::InlineMath(_) | Event::DisplayMath(_) | Event::FootnoteReference(_) => {}
        }
    }

    fn start(&mut self, tag: Tag) {
        let palette = self.look.theme.palette;
        match tag {
            Tag::Heading { .. } => {
                let style = self.format().style.fg(palette.magenta).bold();
                self.formats.push(Format {
                    style,
                    ..Format::default()
                });
            }
            Tag::BlockQuote(kind) => {
                self.end_block();
                self.fill_gap();
                let (style, label) = match kind {
                    None => (self.look.theme.inactive_border, None),
                    Some(kind) => {
                        let (color, label) = match kind {
                            BlockQuoteKind::Note => (palette.blue, "Note"),
                            BlockQuoteKind::Tip => (palette.green, "Tip"),
                            BlockQuoteKind::Important => (palette.magenta, "Important"),
                            BlockQuoteKind::Warning => (palette.yellow, "Warning"),
                            BlockQuoteKind::Caution => (palette.red, "Caution"),
                        };
                        (Style::new().fg(color), Some(label))
                    }
                };
                self.containers.push(Container {
                    marker: None,
                    indent: Span::styled("│ ", style),
                });
                if let Some(label) = label {
                    self.push_row(Line::styled(label, style.bold()).into());
                }
            }
            Tag::CodeBlock(kind) => {
                self.end_block();
                let language = match kind {
                    CodeBlockKind::Fenced(language) => language.into_string(),
                    CodeBlockKind::Indented => String::new(),
                };
                let code = String::new();
                self.verbatim = Some(Verbatim::Code { language, code });
            }
            Tag::HtmlBlock => {
                self.end_block();
                self.verbatim = Some(Verbatim::Html(String::new()));
            }
            Tag::List(first) => {
                self.end_block();
                self.lists.push(first);
            }
            Tag::Item => {
                self.fill_gap();
                let marker = match self.lists.last_mut() {
                    Some(Some(number)) => {
                        *number += 1;
                        format!("{}. ", *number - 1)
                    }
                    _ => "• ".to_owned(),
                };
                self.containers.push(Container {
                    indent: Span::raw(" ".repeat(Span::raw(&marker).width())),
                    marker: Some(Span::styled(marker, self.look.theme.inactive_border)),
                });
            }
            Tag::Table(alignments) => {
                self.end_block();
                self.table.alignments = alignments;
            }
            Tag::TableHead => {
                self.table.rows.push(Vec::new());
                self.push_modifier(Modifier::BOLD);
            }
            Tag::TableRow => self.table.rows.push(Vec::new()),
            Tag::Emphasis => self.push_modifier(Modifier::ITALIC),
            Tag::Strong => self.push_modifier(Modifier::BOLD),
            Tag::Strikethrough => self.push_modifier(Modifier::CROSSED_OUT),
            Tag::Link { dest_url, .. } => {
                let format = self.link_format(&dest_url);
                self.formats.push(format);
            }
            Tag::Image { dest_url, .. } => {
                self.image = Some((String::new(), dest_url.into_string()));
            }
            _ => {}
        }
    }

    fn end(&mut self, tag: TagEnd) {
        match tag {
            TagEnd::Paragraph | TagEnd::Heading(_) => {
                self.end_block();
                self.gap = true;
            }
            TagEnd::BlockQuote(_) => {
                self.end_block();
                self.containers.pop();
                self.gap = true;
            }
            TagEnd::Item => {
                self.end_block();
                self.containers.pop();
            }
            TagEnd::List(_) => {
                self.lists.pop();
                self.gap |= self.lists.is_empty();
            }
            TagEnd::CodeBlock | TagEnd::HtmlBlock => {
                match self.verbatim.take() {
                    Some(Verbatim::Code { language, code }) => self.code(&language, &code),
                    Some(Verbatim::Html(html)) => {
                        self.html(&html);
                        self.end_block();
                    }
                    None => {}
                }
                self.gap = true;
            }
            TagEnd::TableHead => {
                self.formats.pop();
            }
            TagEnd::TableCell => {
                let cell = std::mem::take(&mut self.inline);
                if let Some(row) = self.table.rows.last_mut() {
                    row.push(cell);
                }
            }
            TagEnd::Table => {
                self.table();
                self.gap = true;
            }
            TagEnd::Emphasis | TagEnd::Strong | TagEnd::Strikethrough | TagEnd::Link => {
                self.formats.pop();
            }
            TagEnd::Image => {
                if let Some((description, url)) = self.image.take() {
                    self.image(&description, &url);
                }
            }
            _ => {}
        }
    }

    fn format(&self) -> Format {
        self.formats.last().cloned().unwrap_or(Format {
            style: self.look.theme.default_text,
            ..Format::default()
        })
    }

    fn push_modifier(&mut self, modifier: Modifier) {
        let mut format = self.format();
        format.style = format.style.add_modifier(modifier);
        self.formats.push(format);
    }

    /// The format of text that links to `url`. Only a web page is opened, as anyone may have
    /// written the link.
    fn link_format(&self, url: &str) -> Format {
        let mut format = self.format();
        if is_web_url(url) {
            format.style = format.style.fg(self.look.theme.palette.blue).underlined();
            format.link = Some(Link::Page(url.into()));
        }
        format
    }

    /// Adds `text`, with the URLs in it as links, as on GitHub.
    fn text(&mut self, text: &str) {
        static URL: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(r#"https?://[^\s<>"]*[^\s<>"'.,:;!?*_~)\]]"#).expect("the pattern is valid")
        });
        if self.is_video(text) {
            return self.video(text);
        }
        let text = text.replace('\t', " ");
        let format = self.format();
        let mut start = 0;
        if format.link.is_none() {
            for url in URL.find_iter(&text) {
                self.inline.push(&text[start..url.start()], format.clone());
                self.inline
                    .push(url.as_str(), self.link_format(url.as_str()));
                start = url.end();
            }
        }
        self.inline.push(&text[start..], format);
    }

    /// Whether `text` is an attachment alone on a line of a paragraph, which GitHub shows as a
    /// video: it writes those of images and other files as Markdown.
    fn is_video(&self, text: &str) -> bool {
        is_attachment(text)
            && self.formats.is_empty()
            && self.lists.is_empty()
            && self.table.rows.is_empty()
            && (self.inline.text.is_empty() || self.inline.text.ends_with('\n'))
    }

    fn video(&mut self, url: &str) {
        let format = Format {
            link: Some(Link::Video(url.into())),
            ..self.link_format(url)
        };
        self.inline.push("[video]", format);
    }

    /// An image, or what describes it until it is loaded.
    fn image(&mut self, description: &str, url: &str) {
        let is_in_table = !self.table.rows.is_empty();
        let picture = self.picture(url);
        if !is_in_table && let Some(picture) = picture {
            self.lay_out_inline();
            for row in picture {
                self.push_row(row);
            }
            return;
        }
        self.table.pictures.extend(picture);
        let label = match description.trim() {
            "" => "[image]".to_owned(),
            description => format!("[image: {description}]"),
        };
        let mut format = self.image_format(url);
        format.image = format.link.is_some().then(|| url.into());
        self.inline.push(&label, format);
    }

    /// The image leads where the link it is in does, or to itself.
    fn image_format(&self, url: &str) -> Format {
        match self.format() {
            format if format.link.is_some() => format,
            _ => self.link_format(url),
        }
    }

    /// The rows of the image at `url`, if it can be drawn.
    fn picture(&self, url: &str) -> Option<Vec<TextRow>> {
        let look = self.look;
        let fit = look
            .pictures
            .fit(url, self.inner_width(), look.picture_rows)?;
        let fit = Rc::new(fit);
        let link = self.image_format(url).link;
        let rows = fit.lines().into_iter().map(|line| TextRow {
            links: link
                .iter()
                .map(|it| (0..line.width(), it.clone()))
                .collect(),
            line,
            images: Vec::new(),
            picture: Some(fit.clone()),
        });
        Some(rows.collect())
    }

    /// Adds the text and images of `html`, broken into lines where its elements are.
    fn html(&mut self, html: &str) {
        let mut rest = html;
        while let Some((text, tag)) = rest.split_once('<') {
            self.html_text(text);
            rest = match tag.strip_prefix("!--") {
                Some(comment) => comment.split_once("-->").map_or("", |(_, after)| after),
                None => {
                    let (tag, after) = tag.split_once('>').unwrap_or((tag, ""));
                    self.html_tag(tag);
                    after
                }
            };
        }
        self.html_text(rest);
    }

    fn html_text(&mut self, text: &str) {
        let mut words = text.split_whitespace().collect::<Vec<_>>().join(" ");
        let starts_line = self.inline.text.is_empty() || self.inline.text.ends_with(['\n', ' ']);
        if text.starts_with(char::is_whitespace) && !starts_line {
            words.insert(0, ' ');
        }
        if text.ends_with(char::is_whitespace) && !words.trim().is_empty() {
            words.push(' ');
        }
        self.text(&unescaped(&words));
    }

    /// `tag` is what is between its angle brackets.
    fn html_tag(&mut self, tag: &str) {
        let (closes, tag) = match tag.strip_prefix('/') {
            Some(tag) => (true, tag),
            None => (false, tag),
        };
        let name: String = tag
            .chars()
            .take_while(char::is_ascii_alphanumeric)
            .map(|character| character.to_ascii_lowercase())
            .collect();
        let modifier = match name.as_str() {
            "b" | "strong" | "summary" => Some(Modifier::BOLD),
            "i" | "em" => Some(Modifier::ITALIC),
            "s" | "del" => Some(Modifier::CROSSED_OUT),
            _ => None,
        };
        let breaks_line = matches!(
            name.as_str(),
            "br" | "p" | "div" | "details" | "summary" | "ul" | "ol" | "li" | "table" | "tr"
        ) || name.starts_with('h') && name[1..].parse::<u8>().is_ok();
        if breaks_line && !(self.inline.text.is_empty() || self.inline.text.ends_with('\n')) {
            self.inline.push("\n", Format::default());
        }
        match (name.as_str(), modifier) {
            ("img", _) => {
                if let Some(url) = attribute(tag, "src") {
                    let description = attribute(tag, "alt").unwrap_or_default();
                    self.image(&description, &url);
                }
            }
            ("video", _) => {
                if let Some(url) = attribute(tag, "src").filter(|url| is_attachment(url)) {
                    self.video(&url);
                }
            }
            ("a", _) if closes => {
                self.formats.pop();
            }
            ("a", _) => {
                let format = self.link_format(&attribute(tag, "href").unwrap_or_default());
                self.formats.push(format);
            }
            ("li", _) if !closes => self.inline.push("• ", self.format()),
            (_, Some(_)) if closes => {
                self.formats.pop();
            }
            (_, Some(modifier)) => self.push_modifier(modifier),
            _ => {}
        }
    }

    /// A block of code, or a change that a reviewer suggests, which GitHub has as one.
    fn code(&mut self, language: &str, code: &str) {
        let grey = self.look.theme.inactive_border;
        let style = if language == "suggestion" {
            self.push_row(Line::styled("Suggested change", grey).into());
            Style::new().fg(self.look.theme.palette.green)
        } else {
            self.look.theme.default_text
        };
        self.fill_gap();
        self.containers.push(Container {
            marker: None,
            indent: Span::styled("│ ", grey),
        });
        let lines: Vec<_> = code
            .lines()
            .map(|line| expand_tabs(line, self.look.tab_width))
            .collect();
        let mut text = Text::default();
        let format = Format {
            style,
            ..Format::default()
        };
        text.push(&lines.join("\n"), format);
        for row in text.rows(self.inner_width()) {
            self.push_row(row);
        }
        self.containers.pop();
    }

    fn table(&mut self) {
        const SEPARATOR: &str = " │ ";
        let Table {
            alignments,
            rows,
            pictures,
        } = std::mem::take(&mut self.table);
        let columns = rows.iter().map(Vec::len).max().unwrap_or_default();
        let mut widths = vec![1; columns];
        for row in &rows {
            for (width, cell) in widths.iter_mut().zip(row) {
                *width = cell.width().max(*width);
            }
        }
        let separators = columns.saturating_sub(1) * Span::raw(SEPARATOR).width();
        let room = self.inner_width().saturating_sub(separators).max(columns);
        while widths.iter().sum::<usize>() > room
            && let Some(widest) = widths.iter_mut().max()
        {
            *widest -= 1;
        }
        let grey = self.look.theme.inactive_border;
        for (index, row) in rows.iter().enumerate() {
            let cells: Vec<_> = row
                .iter()
                .zip(&widths)
                .map(|(cell, &width)| cell.rows(width))
                .collect();
            let height = cells.iter().map(Vec::len).max().unwrap_or_default().max(1);
            for line in 0..height {
                let mut shown = TextRow::default();
                for (column, &width) in widths.iter().enumerate() {
                    if column > 0 {
                        shown.append(Line::styled(SEPARATOR, grey).into());
                    }
                    let cell = cells.get(column).and_then(|rows| rows.get(line));
                    let cell = cell.cloned().unwrap_or_default();
                    let left = width.saturating_sub(cell.line.width());
                    let before = match alignments.get(column) {
                        Some(Alignment::Right) => left,
                        Some(Alignment::Center) => left / 2,
                        _ => 0,
                    };
                    shown.append(Line::raw(" ".repeat(before)).into());
                    shown.append(cell);
                    shown.append(Line::raw(" ".repeat(left - before)).into());
                }
                self.push_row(shown);
            }
            if index == 0 {
                let rule: Vec<_> = widths.iter().map(|&width| "─".repeat(width)).collect();
                self.push_row(Line::styled(rule.join("─┼─"), grey).into());
            }
        }
        for picture in pictures {
            self.gap = true;
            for row in picture {
                self.push_row(row);
            }
        }
    }

    /// Lays out the text read since the last block, if there is any.
    fn end_block(&mut self) {
        self.formats.clear();
        self.lay_out_inline();
    }

    fn lay_out_inline(&mut self) {
        let text = std::mem::take(&mut self.inline);
        let shown = text.text.trim_end().len();
        let start = shown - text.text[..shown].trim_start_matches(['\n', ' ']).len();
        for line in wrapped_lines(&text.text[start..shown], self.inner_width()) {
            self.push_row(text.row(start + line.start..start + line.end));
        }
    }

    fn inner_width(&self) -> usize {
        let indents = self.containers.iter().map(|it| it.indent.width());
        self.width.saturating_sub(indents.sum()).max(1)
    }

    fn push_row(&mut self, content: TextRow) {
        self.fill_gap();
        let mut row = TextRow::default();
        for container in &mut self.containers {
            let start = container.marker.take();
            let start = start.unwrap_or_else(|| container.indent.clone());
            row.append(Line::from(start).into());
        }
        row.append(content);
        self.rows.push(row);
    }

    /// Adds the empty row that is to go before what comes next.
    fn fill_gap(&mut self) {
        if std::mem::take(&mut self.gap) && !self.rows.is_empty() {
            let indents = self.containers.iter().map(|it| it.indent.clone());
            self.rows
                .push(Line::from_iter(indents.collect::<Vec<_>>()).into());
        }
    }
}

/// The value of attribute `name` in an HTML `tag`.
fn attribute(tag: &str, name: &str) -> Option<String> {
    let mut rest = tag;
    while let Some((before, after)) = rest.split_once('=') {
        let after = after.trim_start();
        let (value, next) = match after.chars().next()? {
            quote @ ('"' | '\'') => after[1..].split_once(quote)?,
            _ => after.split_once(char::is_whitespace).unwrap_or((after, "")),
        };
        let named = before.split_whitespace().next_back().unwrap_or_default();
        if named.eq_ignore_ascii_case(name) {
            return Some(unescaped(value));
        }
        rest = next;
    }
    None
}

/// `html` with the characters its most common entities stand for.
fn unescaped(html: &str) -> String {
    html.replace("&nbsp;", " ")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&amp;", "&")
}

#[cfg(test)]
mod tests {
    use super::*;
    use poorgit_config::{Background, ThemeConfig};
    use pretty_assertions::assert_eq;

    static THEME: LazyLock<Theme> =
        LazyLock::new(|| Theme::new(&ThemeConfig::default(), Background::Dark));

    thread_local! {
        static NO_PICTURES: &'static Pictures = Box::leak(Box::default());
    }

    fn look() -> Look<'static> {
        Look {
            theme: &THEME,
            tab_width: 4,
            pictures: NO_PICTURES.with(|pictures| *pictures),
            picture_rows: 10,
        }
    }

    fn shown(text: &str, width: usize) -> Vec<String> {
        rows(text, width, look())
            .iter()
            .map(|row| row.line.to_string().trim_end().to_owned())
            .collect()
    }

    #[test]
    fn lays_out_paragraphs_headings_and_rules() {
        assert_eq!(
            shown("# One\ntwo **three** `four`\nfive\n\n---\n\nsix seven", 10),
            [
                "One",
                "",
                "two three",
                "four",
                "five",
                "",
                "──────────",
                "",
                "six seven"
            ]
        );
    }

    #[test]
    fn indents_the_later_rows_of_a_list_item() {
        assert_eq!(
            shown(
                "Do:\n- one two three\n  1. four\n  2. five\n- [x] six\n- [ ] seven\n\nend",
                12
            ),
            [
                "Do:",
                "",
                "• one two",
                "  three",
                "  1. four",
                "  2. five",
                "☑ six",
                "☐ seven",
                "",
                "end",
            ]
        );
        assert_eq!(
            shown("- one\n\n  two\n\n- three", 12),
            ["• one", "", "  two", "", "• three"]
        );
    }

    #[test]
    fn marks_quotes_and_code_with_a_bar() {
        assert_eq!(
            shown("> one\n>\n> two\n\n```rust\nfn a() {\n\tb  c\n}\n```", 20),
            ["│ one", "│", "│ two", "", "│ fn a() {", "│     b  c", "│ }"]
        );
        assert_eq!(
            shown("> [!WARNING]\n> Careful", 20),
            ["│ Warning", "│ Careful"]
        );
        assert_eq!(
            shown("Try\n```suggestion\nlet a = 1;\n```", 20),
            ["Try", "", "Suggested change", "│ let a = 1;"]
        );
    }

    #[test]
    fn a_table_fits_the_width() {
        let table =
            "| Key | What it does |\n|--:|---|\n| `t` | Comment on it |\n| `<enter>` | Go |";
        assert_eq!(
            shown(table, 40),
            [
                "    Key │ What it does",
                "────────┼──────────────",
                "      t │ Comment on it",
                "<enter> │ Go",
            ]
        );
        assert_eq!(
            shown(table, 18),
            [
                "    Key │ What it",
                "        │ does",
                "────────┼─────────",
                "      t │ Comment",
                "        │ on it",
                "<enter> │ Go",
            ]
        );
    }

    #[test]
    fn shows_the_text_of_html_without_its_tags_and_comments() {
        assert_eq!(shown("Adds <!-- a hint -->it.", 40), ["Adds it."]);
        assert_eq!(shown("<!--\na\n\nhint -->\n\nAdds it.", 40), ["Adds it."]);
        assert_eq!(shown("`<!-- kept -->`", 40), ["<!-- kept -->"]);
        assert_eq!(
            shown(
                "<details>\n<summary>More &amp; more</summary>\n\nHidden **text**\n\n</details>\n\nend",
                40
            ),
            ["More & more", "", "Hidden text", "", "end"]
        );
        assert_eq!(shown("a<br>b", 40), ["a", "b"]);
    }

    #[test]
    fn links_text_urls_and_images() {
        let text = "See [the docs](https://a.dev), https://b.dev/x_y. ![A cat](https://c.dev/cat)\n\n\
                    <a href=\"https://d.dev\"><img width=20 src='https://d.dev/dog' alt=\"A dog\"></a>";
        let rows = rows(text, 80, look());
        assert_eq!(
            rows[0].line.to_string(),
            "See the docs, https://b.dev/x_y. [image: A cat]"
        );
        assert_eq!(rows[2].line.to_string(), "[image: A dog]");
        for (row, column, link) in [
            (0, 3, None),
            (0, 4, Some("https://a.dev")),
            (0, 11, Some("https://a.dev")),
            (0, 12, None),
            (0, 14, Some("https://b.dev/x_y")),
            (0, 31, None),
            (0, 33, Some("https://c.dev/cat")),
            (2, 0, Some("https://d.dev")),
        ] {
            assert_eq!(
                rows[row].link_at(column),
                link.map(|link| Link::Page(link.into())).as_ref(),
                "row {row}, column {column}"
            );
        }
    }

    #[test]
    fn shows_an_attachment_alone_on_its_line_as_a_video() {
        let url = "https://github.com/user-attachments/assets/6dc6-47a3";
        let of_video = Link::Video(url.into());
        for (text, expected) in [
            (url.to_owned(), "[video]"),
            (format!("Before:\n{url}\nend"), "[video]"),
            (format!("<video src=\"{url}\" controls></video>"), "[video]"),
        ] {
            let rows = rows(&text, 80, look());
            let shown = rows.iter().find(|row| row.line.to_string() == expected);
            let link = shown.and_then(|row| row.link_at(0));
            assert_eq!(link, Some(&of_video), "{text}");
        }
        for text in [
            format!("- {url}"),
            format!("See {url}"),
            format!("{url} shows it"),
            format!("[{url}]({url})"),
            format!("![A cat]({url})"),
            "https://a.dev/clip.mp4".to_owned(),
            "<video src=\"https://a.dev/clip.mp4\"></video>".to_owned(),
        ] {
            let rows = rows(&text, 80, look());
            let links = rows.iter().flat_map(|row| &row.links);
            let videos = links.filter(|(_, link)| matches!(link, Link::Video(_)));
            assert_eq!(videos.count(), 0, "{text}");
        }
    }

    #[test]
    fn shows_an_image_where_it_is_once_it_is_loaded() -> anyhow::Result<()> {
        let url = "https://a.dev/cat";
        let text = "- one ![A cat](https://a.dev/cat) two\n\n\
                    | a |\n|---|\n| ![A cat](https://a.dev/cat) |\n\nend";
        let kinds = |rows: &[TextRow]| -> Vec<String> {
            let kind = |row: &TextRow| match row.picture {
                Some(_) => format!("image, {} wide", row.line.width()),
                None => row.line.to_string().trim_end().to_owned(),
            };
            rows.iter().map(kind).collect()
        };
        let waiting = rows(text, 40, look());
        assert_eq!(waiting[0].images, [url.into()]);
        assert_eq!(
            kinds(&waiting),
            [
                "• one [image: A cat] two",
                "",
                "a",
                "──────────────",
                "[image: A cat]",
                "",
                "end",
            ]
        );
        let pictures = crate::pictures::tests::pictures(url)?;
        let look = Look {
            pictures: &pictures,
            ..look()
        };
        let shown = rows(text, 40, look);
        assert_eq!(
            kinds(&shown),
            [
                "• one",
                "image, 12 wide",
                "image, 12 wide",
                "  two",
                "",
                "a",
                "──────────────",
                "[image: A cat]",
                "",
                "image, 10 wide",
                "image, 10 wide",
                "",
                "end",
            ]
        );
        assert_eq!(shown[1].link_at(1), None);
        assert_eq!(shown[1].link_at(2), Some(&Link::Page(url.into())));
        assert_eq!(shown[1].link_at(12), None);
        Ok(())
    }

    #[test]
    fn only_links_to_web_pages() {
        for url in [
            "lazygit-edit:///etc/hosts",
            "file:///etc/hosts",
            "docs/a.md",
        ] {
            let rows = rows(&format!("[a]({url})"), 80, look());
            assert_eq!(rows[0].link_at(0), None, "{url}");
        }
    }

    #[test]
    fn rules_and_the_lines_of_a_table_are_grey() {
        let rows = rows("a | b\n--|--\n\n---", 10, look());
        let grey = THEME.inactive_border;
        for (row, column) in [(0, 1), (1, 0), (3, 0)] {
            let spans = &rows[row].line.spans;
            assert_eq!(spans[column].style, grey, "{:?}", rows[row].line);
        }
    }

    #[test]
    fn a_title_has_only_its_code_formatted() {
        let title = |text| -> Vec<String> {
            let rows = title_rows(text, 80, &THEME);
            let spans = rows[0].line.spans.iter();
            spans.map(|span| span.content.to_string()).collect()
        };
        assert_eq!(
            title("Call it `dev`, *not* that"),
            ["Call it ", "dev", ", *not* that"]
        );
        assert_eq!(title("Escape a ` in it"), ["Escape a ` in it"]);
    }

    #[test]
    fn formats_nest() {
        let palette = THEME.palette;
        let row = &rows("**a *b* `c`** d", 80, look())[0];
        let styles: Vec<_> = row
            .line
            .spans
            .iter()
            .map(|span| (span.content.trim(), span.style.add_modifier, span.style.fg))
            .filter(|(text, ..)| !text.is_empty())
            .collect();
        let (bold, italic) = (Modifier::BOLD, Modifier::ITALIC);
        assert_eq!(
            styles,
            [
                ("a", bold, Some(palette.fg)),
                ("b", bold | italic, Some(palette.fg)),
                ("c", bold, Some(palette.cyan)),
                ("d", Modifier::empty(), Some(palette.fg)),
            ]
        );
    }
}

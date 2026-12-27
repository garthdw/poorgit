use std::collections::BTreeMap;
use std::iter::Peekable;
use std::ops::Range;

use anyhow::Result;
use libghostty_vt::Terminal;
use libghostty_vt::color::Rgb;
use libghostty_vt::effect::{OnUnknownSequence, UnknownSequence};
use libghostty_vt::grid_ref::GridRef;
use libghostty_vt::mode::Mode;
use libghostty_vt::point::{Coordinate, Point};
use libghostty_vt::screen::{CellWide, keys};
use libghostty_vt::style::{self, Style, StyleColor};
use libghostty_vt::value::MultiSource;
use osc1717e::Record;

// Long enough for a record naming a deeply nested entity in a deeply nested file.
const UNKNOWN_SEQUENCE_MAX_BYTES: usize = 64 * 1024;
const VIEWPORT_ROWS: u16 = 64;
// Where lazygit cuts a line too, such as a minified file's, which can be megabytes long.
const ROW_MAX_CELLS: usize = 64 * 1024;
/// Erasing to the end of the line.
const ERASES: [&[u8]; 2] = [b"\x1b[K", b"\x1b[0K"];
/// What starts a command of the kitty graphics protocol, and what ends it.
const GRAPHICS_START: &[u8] = b"\x1b_G";
const GRAPHICS_END: &[u8] = b"\x1b\\";
// The protocol has a longer image sent in commands of 4096 bytes of data.
const GRAPHICS_MAX_BYTES: usize = 64 * 1024;

/// The diff pane's terminal. A renderer's output is written to it, and read back as the rows it
/// printed, with the OSC 1717 records each carries. Its rows are counted from the first it had.
pub struct DiffTerminal {
    terminal: Terminal<'static>,
    columns: usize,
    tab_width: usize,
    /// Whether rows wider than `columns` are wrapped.
    wrap: bool,
    /// The style in which the rest of each of the terminal's rows was last erased.
    erased: BTreeMap<usize, Style>,
    /// The margins of rows, by the first of the terminal's rows each is on.
    margins: BTreeMap<usize, Margin>,
    /// The end of the output so far, when it may be the start of one of `ERASES`, of a graphics
    /// command, or of a line end.
    held: Vec<u8>,
    /// The image whose data is still arriving.
    arriving: Option<Image>,
    /// The images that have arrived since they were last taken.
    images: Vec<Image>,
    printing: Printing,
    /// The last of the terminal's rows of the row being printed, when a carriage return has gone
    /// back to the first of them.
    returned_from: Option<usize>,
    /// How many rows have been read.
    read: usize,
    /// The first of the terminal's rows not read yet.
    next: usize,
    /// Which of the terminal's rows each row read starts on, for those the cursor can still reach.
    starts: Vec<usize>,
}

/// The row the cursor is on, which the terminal may have wrapped over several of its own.
#[derive(Default)]
struct Printing {
    /// The first of the terminal's rows it is on.
    start: usize,
    /// The terminal's row it has been followed to.
    followed_to: usize,
    /// How many of its columns are left empty, where a wide character went on to the next row.
    skipped: usize,
}

/// An image the renderer sent with the kitty graphics protocol, shown by the placeholder cells
/// in its rows that are coloured with its id.
#[derive(Clone, Debug, PartialEq)]
pub struct Image {
    pub id: u32,
    /// What sends it to the terminal that poorgit is in.
    pub commands: Vec<u8>,
}

/// One row as the renderer printed it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Row {
    pub text: String,
    /// What `text` is made up of, in order. Text that isn't shown has none.
    runs: Vec<Run>,
    /// What `runs` are in. A run is kept small, as a long row in colour can have thousands.
    formats: Vec<Format>,
    /// The style in which the rest of the row was erased, if it was.
    pub erased: Option<Style>,
    /// The row's distinct OSC 1717 records, left to right.
    pub records: Vec<Record>,
    /// The text on each of the lines a row is wrapped over; empty for one shown on a single line.
    pub lines: Vec<Range<usize>>,
    /// What each of `lines` but the first is shown after.
    margin: Margin,
}

/// What goes in front of the lines a row goes on over when it is wrapped, none of it part of the
/// row's text.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Margin(Vec<(String, Format)>);

impl Margin {
    /// One of `spans`, each in a colour given as red, green and blue, or in the terminal's own.
    /// Each character has to take one column.
    pub fn new(spans: impl IntoIterator<Item = (String, Option<[u8; 3]>)>) -> Self {
        let format = |color: Option<[u8; 3]>| Format {
            style: Style {
                fg_color: color.map_or(StyleColor::None, |[r, g, b]| {
                    StyleColor::Rgb(Rgb { r, g, b })
                }),
                ..Style::default()
            },
            ..Format::default()
        };
        Self(
            spans
                .into_iter()
                .map(|(text, color)| (text, format(color)))
                .collect(),
        )
    }

    fn columns(&self) -> usize {
        self.0.iter().map(|(text, _)| text.chars().count()).sum()
    }
}

/// Text in a row with one format.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Run {
    /// Where in the row's text it ends.
    end: usize,
    /// Index into the row's `formats`.
    format: usize,
}

/// What text in a row is shown in, links to and is under.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Format {
    pub style: Style,
    pub link: Option<Box<str>>,
    /// Index into the row's `records` of the record it is under.
    pub record: Option<usize>,
}

/// A row of unstyled text.
impl From<&str> for Row {
    fn from(text: &str) -> Self {
        Self {
            text: text.into(),
            runs: vec![Run {
                end: text.len(),
                format: 0,
            }],
            formats: vec![Format::default()],
            ..Self::default()
        }
    }
}

impl Row {
    /// How many lines the row is shown on.
    pub fn height(&self) -> usize {
        self.lines.len().max(1)
    }

    /// What is shown on one of the row's lines, by format: its margin, if it has one, then its
    /// text.
    pub fn line(&self, line: usize) -> impl Iterator<Item = (&str, &Format)> {
        let shown = self.lines.get(line).cloned().unwrap_or(0..self.text.len());
        let text = self
            .formatted(shown)
            .map_while(|(text, format)| Some((self.text.get(text)?, format)));
        self.margin_of(line)
            .into_iter()
            .flat_map(|margin| &margin.0)
            .map(|(text, format)| (text.as_str(), format))
            .chain(text)
    }

    /// How many columns of one of the row's lines are in front of its text.
    pub fn margin_columns(&self, line: usize) -> usize {
        self.margin_of(line).map_or(0, Margin::columns)
    }

    fn margin_of(&self, line: usize) -> Option<&Margin> {
        (line > 0).then_some(&self.margin)
    }

    /// The parts of `range` of the row's text, by format.
    pub fn formatted(&self, range: Range<usize>) -> impl Iterator<Item = (Range<usize>, &Format)> {
        let first = self.runs.partition_point(|run| run.end <= range.start);
        let mut start = range.start;
        self.runs.iter().skip(first).map_while(move |run| {
            let text = start..run.end.min(range.end);
            start = run.end;
            (!text.is_empty()).then_some((text, self.formats.get(run.format)?))
        })
    }

    /// The style of the rest of one of the row's lines, if it has one. As in gocui, an erased row
    /// has each line but its last go on in the style of the line's own end.
    pub fn rest(&self, line: usize) -> Option<Style> {
        let erased = self.erased?;
        if line + 1 < self.height() {
            Some(self.line(line).last()?.1.style)
        } else {
            Some(erased)
        }
    }

    /// Links the text in `range`.
    pub fn link(&mut self, range: Range<usize>, link: &str) {
        for at in [range.start, range.end] {
            let index = self.runs.partition_point(|run| run.end < at);
            if let Some(run) = self.runs.get(index).filter(|run| run.end > at) {
                let before = Run { end: at, ..*run };
                self.runs.insert(index, before);
            }
        }
        let mut runs = std::mem::take(&mut self.runs);
        for run in &mut runs {
            if range.start < run.end
                && run.end <= range.end
                && let Some(format) = self.formats.get(run.format).cloned()
            {
                run.format = self.format_index(Format {
                    link: Some(link.into()),
                    ..format
                });
            }
        }
        self.runs = runs;
    }

    /// The index of `format` among the row's, added if it isn't one of the last few: to look
    /// through them all for each cell would take too long in a long row of many.
    fn format_index(&mut self, format: Format) -> usize {
        const LAST: usize = 16;
        let recent = self.formats.len().saturating_sub(LAST);
        self.formats
            .iter()
            .skip(recent)
            .rposition(|other| *other == format)
            .map_or_else(
                || {
                    self.formats.push(format);
                    self.formats.len() - 1
                },
                |index| recent + index,
            )
    }

    /// The index of `record` among the row's, added if it isn't one of them.
    fn record_index(&mut self, record: Record) -> usize {
        self.records
            .iter()
            .position(|other| *other == record)
            .unwrap_or_else(|| {
                self.records.push(record);
                self.records.len() - 1
            })
    }
}

/// Where an OSC 1717 record was written: it covers the cells from there to the next record on
/// the row, or to its end. A record we can't parse still ends the one before it, but covers
/// cells with none.
#[derive(Clone)]
struct PlacedRecord {
    row: usize,
    column: u16,
    record: Option<Record>,
}

#[derive(Default)]
struct Records {
    placed: Vec<PlacedRecord>,
    /// How many of the terminal's rows it no longer has.
    dropped: usize,
}

impl OnUnknownSequence for Records {
    fn on_unknown_sequence<'t>(
        &mut self,
        terminal: &'t Terminal<'_>,
        sequence: UnknownSequence<'t>,
    ) {
        let UnknownSequence::Osc {
            content,
            truncated: false,
            ..
        } = sequence
        else {
            return;
        };
        let Some(payload) = content.strip_prefix(osc1717e::PREFIX.as_bytes()) else {
            return;
        };
        // A bare version is the handshake, which belongs to no row.
        if !payload.contains(&b';') {
            return;
        }
        let (Ok(scrollback), Ok(row), Ok(column), Ok(wraps)) = (
            terminal.scrollback_rows(),
            terminal.cursor_y(),
            terminal.cursor_x(),
            terminal.is_cursor_pending_wrap(),
        ) else {
            return;
        };
        self.placed.push(PlacedRecord {
            row: self.dropped + scrollback + usize::from(row),
            // About to wrap, the cursor is still on the row's last character.
            column: column + u16::from(wraps),
            record: std::str::from_utf8(payload).ok().and_then(osc1717e::parse),
        });
    }
}

impl DiffTerminal {
    /// A terminal for output laid out to `columns`, with a tab stop every `tab_width` columns.
    /// Rows it prints wider than that are wrapped if `wrap` is set.
    pub fn new(columns: u16, tab_width: u16, wrap: bool) -> Result<Self> {
        let tab_width = tab_width.max(1);
        // Longer rows wrap, to be joined again as they are read. Past `columns` leaves most rows
        // in one piece.
        let mut terminal = Terminal::new((columns + 1).next_multiple_of(tab_width), VIEWPORT_ROWS)?;
        terminal
            .register_effects(Records::default())?
            .with_on_unknown_sequence()?;
        terminal
            .set_unknown_max_bytes(UNKNOWN_SEQUENCE_MAX_BYTES)?
            // No row may be dropped before it is read.
            .set_scrollback_max_bytes(Some(usize::MAX))?
            .set_scrollback_max_lines(None)?
            // Output read without a pty has bare line feeds.
            .set_mode(Mode::LINEFEED, true)?;
        Ok(Self {
            terminal,
            columns: columns.into(),
            tab_width: tab_width.into(),
            wrap,
            erased: BTreeMap::new(),
            margins: BTreeMap::new(),
            held: Vec::new(),
            arriving: None,
            images: Vec::new(),
            printing: Printing::default(),
            returned_from: None,
            read: 0,
            next: 0,
            starts: Vec::new(),
        })
    }

    pub fn write(&mut self, bytes: &[u8]) -> Result<()> {
        let bytes = [&std::mem::take(&mut self.held), bytes].concat();
        let mut bytes = bytes.as_slice();
        while let Some(at) = (0..bytes.len()).find(|&at| match bytes[at] {
            b'\t' | b'\x1b' => true,
            b'\r' => bytes.get(at + 1) != Some(&b'\n'),
            b'\n' => self.returned_from.is_some(),
            _ => false,
        }) {
            let (text, rest) = bytes.split_at(at);
            self.terminal.vt_write(text);
            let mut length = 1;
            if rest.starts_with(b"\t") {
                self.write_tab()?;
            } else if rest == b"\r" {
                self.held = rest.to_vec();
                return Ok(());
            } else if rest.starts_with(b"\r") {
                self.return_to_start()?;
            } else if rest.starts_with(b"\n") {
                self.leave_row()?;
            } else if let Some(erase) = ERASES.iter().find(|erase| rest.starts_with(erase)) {
                length = erase.len();
                self.follow_cursor()?;
                let style = self.terminal.cursor_visual_style()?;
                self.erased.insert(self.printing.followed_to, style);
                // About to wrap, the cursor is still on the row's last character, which this
                // would erase.
                if self.returned_from.take().is_some() {
                    // The terminal's rows after this one are more of the same line.
                    self.terminal.vt_write(b"\x1b[J");
                } else if !self.terminal.is_cursor_pending_wrap()? {
                    self.terminal.vt_write(erase);
                }
            } else if let Some(command) = graphics_command(rest) {
                length = command.len();
                self.receive_graphics(command);
            } else if ERASES.iter().any(|erase| erase.starts_with(rest))
                || may_be_graphics_command(rest)
            {
                self.held = rest.to_vec();
                return Ok(());
            } else {
                self.terminal.vt_write(&rest[..length]);
            }
            bytes = &rest[length..];
        }
        self.terminal.vt_write(bytes);
        Ok(())
    }

    /// Gives the row being printed `margin`.
    pub fn set_margin(&mut self, margin: Margin) -> Result<()> {
        self.follow_cursor()?;
        self.margins.insert(self.printing.start, margin);
        Ok(())
    }

    /// Keeps the image data in `command`, if it may be passed on to the terminal poorgit is in.
    fn receive_graphics(&mut self, command: &[u8]) {
        let arriving = self.arriving.take();
        let Some(keys) = graphics_keys(command) else {
            return;
        };
        let image = if keys.keys().copied().eq(["m", "q"]) {
            arriving
        } else if ["U", "a", "q"].iter().all(|key| keys.contains_key(key)) {
            keys.get("i")
                .and_then(|id| id.parse().ok())
                .map(|id| Image {
                    id,
                    commands: Vec::new(),
                })
        } else {
            None
        };
        let Some(mut image) = image else {
            return;
        };
        image.commands.extend_from_slice(command);
        if keys.get("m") == Some(&"1") {
            self.arriving = Some(image);
        } else {
            self.images.push(image);
        }
    }

    /// The images that have arrived since they were last taken.
    pub fn take_images(&mut self) -> Vec<Image> {
        std::mem::take(&mut self.images)
    }

    /// Returns the cursor to the start of the row being printed. A carriage return alone would only
    /// reach the start of the terminal row the cursor is on, which can be midway through a wrapped row.
    fn return_to_start(&mut self) -> Result<()> {
        self.follow_cursor()?;
        self.terminal.vt_write(b"\r");
        let Printing {
            start, followed_to, ..
        } = self.printing;
        if start < followed_to {
            self.returned_from = self.returned_from.max(Some(followed_to));
            self.terminal
                .vt_write(format!("\x1b[{}A", followed_to - start).as_bytes());
        }
        Ok(())
    }

    /// Goes on to the next row from one a carriage return went back over.
    fn leave_row(&mut self) -> Result<()> {
        self.follow_cursor()?;
        if let Some(last) = self.returned_from.take()
            && last > self.printing.followed_to
        {
            let down = last - self.printing.followed_to;
            self.terminal.vt_write(format!("\x1b[{down}B").as_bytes());
        }
        self.terminal.vt_write(b"\n");
        Ok(())
    }

    /// Prints the spaces to the next tab stop: the terminal's own tab stops at its last column
    /// rather than going on to the next row.
    fn write_tab(&mut self) -> Result<()> {
        self.follow_cursor()?;
        let column = (self.printing.followed_to - self.printing.start)
            * usize::from(self.terminal.cols()?)
            + usize::from(self.terminal.cursor_x()?)
            + usize::from(self.terminal.is_cursor_pending_wrap()?)
            - self.printing.skipped;
        let spaces = self.tab_width - column % self.tab_width;
        self.terminal.vt_write(&b" ".repeat(spaces));
        Ok(())
    }

    /// The rows printed since the last read, without the one still being printed unless the
    /// output is `done`, and how many of the rows read before they follow. Those after that have
    /// been printed over, the cursor having moved up.
    pub fn read(&mut self, done: bool) -> Result<(usize, Vec<Row>)> {
        self.follow_cursor()?;
        while self.next > self.printing.start
            && let Some(start) = self.starts.pop()
        {
            self.next = start;
            self.read -= 1;
        }
        let from = self.read;
        let cursor_row = self.printing.followed_to;
        let records = &self.terminal.effect_handler::<Records>()?.placed;
        // A final line feed leaves the cursor on a row nothing was printed to.
        let printed_to = self.terminal.cursor_x()? > 0
            || self.returned_from.is_some()
            || cursor_row > self.printing.start
            || records.iter().any(|record| record.row == cursor_row);
        let end = if done && printed_to {
            self.returned_from.unwrap_or(0).max(cursor_row) + 1
        } else {
            self.printing.start
        };
        let mut placed: Vec<PlacedRecord> = records
            .iter()
            .filter(|record| (self.next..end).contains(&record.row))
            .cloned()
            .collect();
        placed.sort_by_key(|record| (record.row, record.column));
        let mut placed = placed.into_iter().peekable();
        let mut rows = Vec::new();
        while self.next < end {
            let mut next = self.next + 1;
            while next < end && self.terminal_row(next - 1)?.is_wrapped()? {
                next += 1;
            }
            rows.push(self.read_row(self.next..next, &mut placed)?);
            self.starts.push(self.next);
            self.next = next;
        }
        self.read += rows.len();
        self.drop_read()?;
        Ok((from, rows))
    }

    /// Frees the rows read that the cursor can't reach any more.
    fn drop_read(&mut self) -> Result<()> {
        let scrollback = self.terminal.scrollback_rows()?;
        let reachable = self.dropped()? + scrollback;
        self.starts.retain(|&start| start >= reachable);
        self.terminal
            .set_scrollback_max_lines(Some(reachable.saturating_sub(self.next)))?
            .set_scrollback_max_lines(None)?;
        let kept = self.terminal.scrollback_rows()?;
        let unread = self.next.min(reachable);
        let records = self.terminal.effect_handler_mut::<Records>()?;
        records.dropped += scrollback - kept;
        records.placed.retain(|record| record.row >= unread);
        self.erased = self.erased.split_off(&unread);
        self.margins = self.margins.split_off(&unread);
        Ok(())
    }

    fn dropped(&self) -> Result<usize> {
        Ok(self.terminal.effect_handler::<Records>()?.dropped)
    }

    /// Brings `printing` to the cursor, from where it was followed to, so that a long row isn't
    /// gone over again for each of its tabs.
    fn follow_cursor(&mut self) -> Result<()> {
        let dropped = self.dropped()?;
        let cursor_row =
            dropped + self.terminal.scrollback_rows()? + usize::from(self.terminal.cursor_y()?);
        if cursor_row < self.printing.followed_to {
            let mut start = cursor_row;
            while start > dropped && self.terminal_row(start)?.is_wrap_continuation()? {
                start -= 1;
            }
            self.printing = Printing {
                start,
                followed_to: start,
                skipped: 0,
            };
        }
        for row in self.printing.followed_to..cursor_row {
            if self.terminal_row(row)?.is_wrapped()? {
                let last = self
                    .cell(self.screen_row(row)?, self.terminal.cols()? - 1)?
                    .cell()?;
                self.printing.skipped += usize::from(last.wide()? == CellWide::SpacerHead);
            } else {
                self.printing.start = row + 1;
                self.printing.skipped = 0;
            }
        }
        self.printing.followed_to = cursor_row;
        Ok(())
    }

    fn terminal_row(&self, row: usize) -> Result<libghostty_vt::screen::Row> {
        Ok(self.cell(self.screen_row(row)?, 0)?.row()?)
    }

    /// Where one of the terminal's rows is on its screen, which starts at the first not dropped.
    fn screen_row(&self, row: usize) -> Result<u32> {
        Ok(u32::try_from(row - self.dropped()?)?)
    }

    fn cell(&self, screen_row: u32, x: u16) -> Result<GridRef<'_>> {
        Ok(self
            .terminal
            .grid_ref(Point::Screen(Coordinate { x, y: screen_row }))?)
    }

    /// The row that is on `rows` of the terminal's, with the records `placed` on them.
    fn read_row(
        &self,
        rows: Range<usize>,
        placed: &mut Peekable<impl Iterator<Item = PlacedRecord>>,
    ) -> Result<Row> {
        let mut row = Row {
            erased: self
                .erased
                .range(rows.clone())
                .next_back()
                .map(|(_, &style)| style),
            ..Row::default()
        };
        let mut cells = Vec::new();
        let mut record = None;
        // Where the text ends without the empty cells after it.
        let mut text_end = 0;
        let columns = self.terminal.cols()?;
        for y in rows.clone() {
            let screen_row = self.screen_row(y)?;
            // Ghostty sets it for any cell of the row with more than its one codepoint.
            let clustered = self.cell(screen_row, 0)?.row()?.has_grapheme_cluster()?;
            // Each cell's style is looked up, and its format found, only when it differs from the
            // cell before's. Style ids are kept apart for each of Ghostty's pages, which hold
            // whole rows of the terminal's.
            let mut last_style: Option<(style::Id, Style, bool)> = None;
            let mut last_format: Option<(style::Id, Option<usize>, usize)> = None;
            for x in 0..columns {
                while let Some(placed) =
                    placed.next_if(|placed| (placed.row, placed.column) <= (y, x))
                {
                    record = placed.record.map(|record| row.record_index(record));
                }
                if cells.len() == ROW_MAX_CELLS {
                    continue;
                }
                let grid_ref = self.cell(screen_row, x)?;
                let (Some(wide), Some(codepoint), Some(style_id), Some(linked)) =
                    grid_ref.cell()?.get_multi::<(
                        keys::Wide,
                        keys::Codepoint,
                        keys::StyleId,
                        keys::HasHyperlink,
                    )>(Default::default())?
                else {
                    anyhow::bail!("libghostty has no width, text, style or link for a cell");
                };
                let width = match wide {
                    CellWide::SpacerTail | CellWide::SpacerHead => continue,
                    CellWide::Wide => 2,
                    CellWide::Narrow => 1,
                };
                let start = row.text.len();
                cells.push(Cell { start, width });
                if clustered {
                    push_text(&grid_ref, &mut row.text)?;
                } else if codepoint != '\0' {
                    row.text.push(codepoint);
                }
                let (_, style, default) = match last_style {
                    Some(last) if last.0 == style_id => last,
                    _ => {
                        let style = grid_ref.style()?;
                        *last_style.insert((style_id, style, style.is_default()))
                    }
                };
                let empty = row.text.len() == start;
                if empty {
                    // As one the cursor moved past.
                    row.text.push(' ');
                }
                let end = row.text.len();
                if !empty || !default {
                    text_end = end;
                }
                let format = match last_format {
                    Some((id, last_record, format))
                        if !linked && id == style_id && last_record == record =>
                    {
                        format
                    }
                    _ => {
                        let link = if linked {
                            Some(hyperlink(&grid_ref)?)
                        } else {
                            None
                        };
                        row.format_index(Format {
                            style,
                            link,
                            record,
                        })
                    }
                };
                last_format = (!linked).then_some((style_id, record, format));
                match row.runs.last_mut() {
                    Some(run) if run.format == format => run.end = end,
                    _ => row.runs.push(Run { end, format }),
                }
            }
        }
        while let Some(placed) = placed.next_if(|placed| placed.row < rows.end) {
            if let Some(record) = placed.record {
                row.record_index(record);
            }
        }
        row.text.truncate(text_end);
        row.text.shrink_to_fit();
        cells.retain(|cell| cell.start < text_end);
        if self.wrap {
            // One that leaves too little room for the text is left out.
            let margin = self
                .margins
                .get(&rows.start)
                .filter(|margin| margin.columns() <= self.columns / 2);
            let room = self.columns - margin.map_or(0, Margin::columns);
            row.lines = wrap(&row.text, &cells, self.columns, room);
            if let Some(margin) = margin.filter(|_| !row.lines.is_empty()) {
                row.margin = margin.clone();
            }
        }
        let whole = row.runs.partition_point(|run| run.end < text_end);
        row.runs.truncate(whole + usize::from(text_end > 0));
        row.runs.shrink_to_fit();
        row.formats.shrink_to_fit();
        if let Some(run) = row.runs.last_mut() {
            run.end = text_end;
        }
        Ok(row)
    }
}

/// A cell of a row being read: where in the row's text it starts, and the columns it takes.
struct Cell {
    start: usize,
    width: usize,
}

/// Which of `text` is on each line it takes in `columns`, or in `room` on each but the first,
/// broken as gocui's `lineWrap` breaks it: at the last space, which is left out, or after the last
/// hyphen, else at the edge. That takes in a diff's own `-`, or the space before a line of context,
/// which is left on a line by itself when the rest has no other break in reach.
fn wrap(text: &str, cells: &[Cell], columns: usize, room: usize) -> Vec<Range<usize>> {
    let mut lines = Vec::new();
    let mut columns = columns;
    let mut start = 0;
    let mut taken = 0;
    // Where the last break in reach ends the line and starts the next, and the columns up to it.
    let mut last_break = None;
    for (index, cell) in cells.iter().enumerate() {
        let at = cell.start;
        let character = text.as_bytes().get(at);
        let (space, hyphen) = (character == Some(&b' '), character == Some(&b'-'));
        taken += cell.width;
        if taken <= columns {
            if space || hyphen {
                last_break = Some((at + usize::from(hyphen), at + 1, taken));
            }
            continue;
        }
        if space {
            lines.push(start..at);
            (start, taken) = (at + 1, 0);
            columns = room;
        } else if let Some((end, next, columns_to)) = last_break.filter(|_| !hyphen) {
            lines.push(start..end);
            (start, taken) = (next, taken - columns_to);
            columns = room;
        }
        // Without a break, or when what it moves down still doesn't fit, as where there is less
        // room than on the line before, or a wide character leaves it a column too long.
        while taken > columns && start < at {
            let mut kept = 0;
            let first = cells.partition_point(|cell| cell.start < start);
            let cut = cells
                .iter()
                .take(index)
                .skip(first)
                .find(|cell| {
                    kept += cell.width;
                    kept > columns && cell.start > start
                })
                .map_or(at, |cell| {
                    kept -= cell.width;
                    cell.start
                });
            lines.push(start..cut);
            (start, taken) = (cut, taken - kept);
            columns = room;
        }
        last_break = None;
    }
    if !lines.is_empty() {
        lines.push(start..text.len());
    }
    lines
}

/// The graphics command `output` starts with, if all of it is there. libghostty would drop it, as
/// it is built without the protocol.
fn graphics_command(output: &[u8]) -> Option<&[u8]> {
    let data = output.strip_prefix(GRAPHICS_START)?;
    let end = GRAPHICS_START.len() + data.iter().position(|&byte| byte == b'\x1b')?;
    output
        .get(end..)?
        .starts_with(GRAPHICS_END)
        .then(|| output.get(..end + GRAPHICS_END.len()))?
}

/// Whether `output` may turn out to start with a graphics command once more of it has arrived.
fn may_be_graphics_command(output: &[u8]) -> bool {
    match output.strip_prefix(GRAPHICS_START) {
        Some(data) => {
            let escape = data.iter().position(|&byte| byte == b'\x1b');
            output.len() <= GRAPHICS_MAX_BYTES && escape.is_none_or(|at| at + 1 == data.len())
        }
        None => GRAPHICS_START.starts_with(output),
    }
}

/// The keys of a graphics command that may be passed on. A diff can hold any bytes, so that is
/// only one that sends an image in the command itself, rather than as a file for the terminal to
/// read, to be shown by placeholder cells alone, and that gets no answer, which poorgit would read
/// as keys.
fn graphics_keys(command: &[u8]) -> Option<BTreeMap<&str, &str>> {
    let command = command
        .strip_prefix(GRAPHICS_START)?
        .strip_suffix(GRAPHICS_END)?;
    let (keys, data) = std::str::from_utf8(command).ok()?.split_once(';')?;
    let keys: BTreeMap<&str, &str> = keys
        .split(',')
        .map(|key| key.split_once('='))
        .collect::<Option<_>>()?;
    let allowed = keys.iter().all(|(&key, &value)| match key {
        "a" => value == "T",
        "U" => value == "1",
        "q" => value == "2",
        "o" => value == "z",
        "f" | "i" | "c" | "r" | "s" | "v" | "m" => value.parse::<u32>().is_ok(),
        _ => false,
    });
    // Other characters could end the command early, and have the terminal act on the rest.
    let base64 = data
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || b"+/=".contains(&byte));
    (allowed && base64).then_some(keys)
}

/// Adds the cell's text to `text`.
fn push_text(grid_ref: &GridRef<'_>, text: &mut String) -> Result<()> {
    let mut graphemes = ['\0'; 8];
    match grid_ref.graphemes(&mut graphemes) {
        Err(libghostty_vt::Error::OutOfSpace { required }) => {
            let mut graphemes = vec!['\0'; required];
            let length = grid_ref.graphemes(&mut graphemes)?;
            text.extend(graphemes.iter().take(length));
        }
        length => text.extend(graphemes.iter().take(length?)),
    }
    Ok(())
}

fn hyperlink(grid_ref: &GridRef<'_>) -> Result<Box<str>> {
    let mut uri = vec![0; 256];
    let length = match grid_ref.hyperlink_uri(&mut uri) {
        Err(libghostty_vt::Error::OutOfSpace { required }) => {
            uri.resize(required, 0);
            grid_ref.hyperlink_uri(&mut uri)?
        }
        result => result?,
    };
    uri.truncate(length);
    Ok(String::from_utf8_lossy(&uri).into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    fn grid(columns: u16, output: &str) -> Vec<Row> {
        tabbed_grid(columns, 4, output)
    }

    fn tabbed_grid(columns: u16, tab_width: u16, output: &str) -> Vec<Row> {
        let mut terminal = DiffTerminal::new(columns, tab_width, true).expect("terminal");
        terminal.write(output.as_bytes()).expect("written");
        terminal.read(true).expect("rows").1
    }

    fn text(row: &Row) -> &str {
        &row.text
    }

    /// The record each character of the row is under.
    fn covered(row: &Row) -> Vec<Option<usize>> {
        (0..row.height())
            .flat_map(|line| row.line(line))
            .flat_map(|(text, format)| text.chars().map(|_| format.record))
            .collect()
    }

    fn record(payload: &str) -> String {
        format!("\x1b]1717;{payload}\x07")
    }

    fn records(payloads: &[&str]) -> Vec<Record> {
        payloads
            .iter()
            .map(|payload| osc1717e::parse(payload).expect("a valid record"))
            .collect()
    }

    #[test]
    fn sets_a_tab_stop_every_tab_width_columns() {
        let columns_of = |tab_width: u16| -> Vec<usize> {
            let grid = tabbed_grid(20, tab_width, "a\tb\tc\nd\te\n");
            grid.iter()
                .flat_map(|row| {
                    row.text
                        .match_indices(char::is_alphabetic)
                        .map(|(column, _)| column)
                })
                .collect()
        };
        assert_eq!(columns_of(2), [0, 2, 4, 0, 2]);
        assert_eq!(columns_of(4), [0, 4, 8, 0, 4], "on every row");
        assert_eq!(columns_of(3), [0, 3, 6, 0, 3]);
    }

    #[test]
    fn reads_back_the_rows_printed() {
        let grid = grid(20, "first\nsecond\n");
        assert_eq!(
            grid.iter().map(text).collect::<Vec<_>>(),
            ["first", "second"]
        );
    }

    #[test]
    fn a_record_covers_the_rest_of_its_row() {
        let line = "1;a;3;;foo.txt";
        let grid = grid(20, &format!("ab{}cd\nef\n", record(line)));
        assert_eq!(grid[0].records, records(&[line]));
        assert_eq!(covered(&grid[0]), [None, None, Some(0), Some(0)]);
        assert_eq!(grid[1].records, records(&[]));
    }

    #[test]
    fn records_written_together_all_belong_to_the_row() {
        let file = "1;f;;;foo.txt";
        let hunk = "1;h;1;;foo.txt";
        let grid = grid(
            20,
            &format!("{}{}@@ -1 +1 @@\n", record(file), record(hunk)),
        );
        assert_eq!(grid[0].records, records(&[file, hunk]));
        assert_eq!(covered(&grid[0])[0], Some(1));
    }

    #[test]
    fn a_record_after_the_text_still_belongs_to_its_row() {
        let line = "1;c;1;;foo.txt";
        let grid = grid(20, &format!("same{}\nnext\n", record(line)));
        assert_eq!(grid.len(), 2);
        assert_eq!(grid[0].records, records(&[line]));
    }

    #[test]
    fn a_side_by_side_row_carries_both_sides() {
        let deleted = "1;d;2;2;foo.txt";
        let added = "1;a;2;;foo.txt";
        let grid = grid(
            20,
            &format!("{}old  {}new\n", record(deleted), record(added)),
        );
        assert_eq!(grid[0].records, records(&[deleted, added]));
        assert_eq!(
            covered(&grid[0]),
            [
                Some(0),
                Some(0),
                Some(0),
                Some(0),
                Some(0),
                Some(1),
                Some(1),
                Some(1)
            ]
        );
    }

    #[test]
    fn the_same_record_twice_is_listed_once() {
        let line = "1;c;1;;foo.txt";
        let grid = grid(20, &format!("{}a{}b\n", record(line), record(line)));
        assert_eq!(grid[0].records, records(&[line]));
    }

    #[test]
    fn the_handshake_belongs_to_no_row() {
        let grid = grid(20, &format!("{}text\n", record("1")));
        assert_eq!(grid[0].records, records(&[]));
    }

    #[test]
    fn a_record_we_cannot_parse_ends_the_one_before_it() {
        let line = "1;c;1;;foo.txt";
        let grid = grid(20, &format!("{}ab{}cd\n", record(line), record("9;z")));
        assert_eq!(grid[0].records, records(&[line]));
        assert_eq!(covered(&grid[0]), [Some(0), Some(0), None, None]);
    }

    #[test]
    fn rows_scrolled_out_of_the_viewport_keep_their_records() {
        let output: String = (1..=200)
            .map(|line| format!("{}line {line}\n", record(&format!("1;c;{line};;foo.txt"))))
            .collect();
        let grid = grid(20, &output);
        assert_eq!(grid.len(), 200);
        assert_eq!(text(&grid[149]), "line 150");
        assert_eq!(grid[149].records, records(&["1;c;150;;foo.txt"]));
    }

    #[test]
    fn a_row_longer_than_the_terminal_is_read_whole() {
        let line = "1;a;1;;foo.txt";
        let grid = grid(
            4,
            &format!("{}{}\nnext\n", record(line), "abcdefgh".repeat(9)),
        );
        assert_eq!(
            grid.iter().map(text).collect::<Vec<_>>(),
            [&*"abcdefgh".repeat(9), "next"]
        );
        assert_eq!(grid[0].records, records(&[line]));
        assert!(covered(&grid[0]).iter().all(|record| *record == Some(0)));
    }

    #[test]
    fn a_row_of_megabytes_is_cut_off() {
        let grid = grid(100, &format!("{}\nnext\n", "a".repeat(100_000)));
        assert_eq!(grid.len(), 2);
        assert_eq!(grid[0].text.len(), ROW_MAX_CELLS);
        assert_eq!(text(&grid[1]), "next");
    }

    #[test]
    fn a_wide_character_moved_to_the_next_row_leaves_no_gap() {
        for before in 0..9 {
            let line = format!("{}界d", "a".repeat(before));
            assert_eq!(text(&grid(4, &line)[0]), line);
        }
    }

    #[test]
    fn a_tab_reaches_its_stop_on_the_next_row() {
        for before in 0..20 {
            let line = format!("{}\tb\n", "a".repeat(before));
            assert_eq!(grid(4, &line)[0].text.len(), before / 4 * 4 + 5, "{before}");
            let line = format!("a{}\tb\n", "界".repeat(before));
            let columns = 1 + 2 * before;
            assert_eq!(
                grid(4, &line)[0].text.chars().count() + before,
                columns / 4 * 4 + 5,
                "{before} wide"
            );
        }
    }

    #[test]
    fn what_follows_a_full_terminal_row_leaves_it_whole() {
        let first = "1;d;1;1;foo.txt";
        let second = "1;a;1;;foo.txt";
        for length in 1..20 {
            let line = "a".repeat(length);
            let output = format!(
                "{}{line}\x1b[41m\x1b[K\x1b[m\n{line}\x1b[m\n{line}{}b\n",
                record(first),
                record(second)
            );
            let grid = grid(4, &output);
            assert_eq!(
                grid.iter().map(text).collect::<Vec<_>>(),
                [&*line, &*line, &*format!("{line}b")]
            );
            assert_eq!(
                covered(&grid[2]),
                [vec![None; length], vec![Some(0)]].concat()
            );
        }
    }

    #[test]
    fn a_row_is_read_once_it_is_printed_whole() {
        let mut terminal = DiffTerminal::new(4, 4, true).expect("terminal");
        let mut read = |output: &str, done| {
            terminal.write(output.as_bytes()).expect("written");
            let (_, rows) = terminal.read(done).expect("rows");
            rows.into_iter().map(|row| row.text).collect::<Vec<_>>()
        };
        assert_eq!(read("one\ntwo tw", false), ["one"]);
        assert_eq!(read("o two two two", false), [""; 0]);
        assert_eq!(read(" two\nthree", false), ["two two two two two two"]);
        assert_eq!(read("", true), ["three"]);
    }

    #[test]
    fn wraps_where_lazygit_does() {
        let wrapped = |columns, line: &str| -> Vec<String> {
            let row = grid(columns, line).remove(0);
            (0..row.height())
                .map(|line| row.line(line).map(|(text, _)| text).collect())
                .collect()
        };
        assert_eq!(wrapped(10, "+a short 1"), ["+a short 1"]);
        assert_eq!(
            wrapped(10, "+the quick brown fox"),
            ["+the quick", "brown fox"],
            "at a space past the edge"
        );
        assert_eq!(
            wrapped(10, "+the slower brown fox"),
            ["+the", "slower", "brown fox"],
            "at the last space"
        );
        assert_eq!(
            wrapped(10, "+so well-earned"),
            ["+so well-", "earned"],
            "after a hyphen"
        );
        assert_eq!(
            wrapped(10, "+123456789012345678901"),
            ["+123456789", "0123456789", "01"],
            "at the edge"
        );
        assert_eq!(
            wrapped(10, "-12345678901"),
            ["-", "1234567890", "1"],
            "a deletion's own hyphen"
        );
        assert_eq!(
            wrapped(10, " 12345678901"),
            ["", "1234567890", "1"],
            "the space of a line of context"
        );
        assert_eq!(
            wrapped(10, "+\t\tindented"),
            ["+      ", "indented"],
            "a tab's spaces"
        );
        assert_eq!(
            wrapped(10, "+日本語日本語日本語"),
            ["+日本語日", "本語日本語"],
            "before a wide character with a column left"
        );
    }

    /// What is shown of `output` in a row with `margin`, by line.
    fn shown_after(margin: &str, columns: u16, output: &str) -> Vec<String> {
        let mut terminal = DiffTerminal::new(columns, 4, true).expect("terminal");
        terminal.write(b"above\n").expect("written");
        terminal
            .set_margin(Margin::new([(margin.to_owned(), None)]))
            .expect("set");
        terminal.write(output.as_bytes()).expect("written");
        let (_, rows) = terminal.read(true).expect("rows");
        assert_eq!(rows[1].text, output, "the margin is no part of the text");
        (0..rows[1].height())
            .map(|line| rows[1].line(line).map(|(text, _)| text).collect())
            .collect()
    }

    #[test]
    fn goes_on_after_the_rows_margin() {
        assert_eq!(
            shown_after("│ ", 12, "│ the quick brown fox"),
            ["│ the quick", "│ brown fox"]
        );
        assert_eq!(
            shown_after("│ │ ", 10, "a 12345678 b"),
            ["a 12345678", "│ │ b"],
            "the first line has all of the columns"
        );
        assert_eq!(
            shown_after("│ │ ", 10, "ab 123456789 b"),
            ["ab", "│ │ 123456", "│ │ 789 b"],
            "a word that only fits without the margin"
        );
        assert_eq!(
            shown_after("│ │ │ ", 10, "the quick brown"),
            ["the quick", "brown"],
            "it takes more than half of the columns"
        );
    }

    #[test]
    fn wraps_every_character_into_the_columns() {
        let line = format!("-{} well-{}", "界".repeat(12), "日a".repeat(30));
        for (columns, margin) in (1..40).flat_map(|columns| [(columns, ""), (columns, "│ ")]) {
            let lines = shown_after(margin, columns, &line);
            let width = |text: &String| -> usize {
                text.chars()
                    .map(|c| if c.is_ascii() || c == '│' { 1 } else { 2 })
                    .sum()
            };
            assert!(
                lines.iter().all(
                    |line| width(line) <= columns.max(margin.chars().count() as u16 + 2).into()
                ),
                "{columns}: {lines:?}"
            );
            assert_eq!(
                lines.concat().replace([' ', '│'], ""),
                line.replace(' ', ""),
                "{columns}"
            );
        }
    }

    #[test]
    fn an_erased_row_goes_on_in_its_colour() {
        let rest = |line: &str| -> Vec<Option<u8>> {
            let mut terminal = DiffTerminal::new(10, 4, true).expect("terminal");
            // In pieces, as a pty may hand it over.
            for byte in line.as_bytes() {
                terminal.write(&[*byte]).expect("written");
            }
            let row = terminal.read(true).expect("rows").1.remove(0);
            (0..row.height())
                .map(|line| match row.rest(line)?.bg_color {
                    StyleColor::Palette(index) => Some(index.0),
                    _ => None,
                })
                .collect()
        };
        assert_eq!(rest("\x1b[41mhi\x1b[K\x1b[m\n"), [Some(1)]);
        assert_eq!(rest("\x1b[41mhi\x1b[m\x1b[41m\x1b[0K\x1b[m\n"), [Some(1)]);
        assert_eq!(rest("\x1b[41mhi\x1b[m\n"), [None]);
        assert_eq!(
            rest("\x1b[41maaa bbb\x1b[42m ccc\x1b[K\x1b[m\n"),
            [Some(1), Some(2)],
            "in the colour each line ends in"
        );
        assert_eq!(
            rest(&format!("{}\x1b[41mfull\x1b[K\x1b[m\n", "a".repeat(8))),
            [Some(1), Some(1)],
            "where the terminal is about to wrap"
        );
    }

    #[test]
    fn a_carriage_return_goes_to_the_start_of_a_wrapped_row() {
        let line = "a".repeat(30);
        let over = format!("bbb{}", "a".repeat(27));
        for (output, expected) in [
            (format!("{line}\r\nnext\r\n"), [&*line, "next"]),
            (format!("{line}\rbbb\r\nnext\r\n"), [&*over, "next"]),
            (format!("{line}\rbbb\nnext"), [&*over, "next"]),
            // As git shows a line ending in CRLF.
            (format!("{line}\x1b[41m\r\x1b[m\r\nnext"), [&*line, "next"]),
            (format!("{line}\r\x1b[Kshort\r\nnext"), ["short", "next"]),
            (format!("first\r\n{line}\rbbb"), ["first", &*over]),
            (format!("first\r\n{line}\r\x1b[m"), ["first", &*line]),
        ] {
            assert_eq!(
                grid(10, &output).iter().map(text).collect::<Vec<_>>(),
                expected,
                "{output:?}"
            );
            let mut terminal = DiffTerminal::new(10, 4, true).expect("terminal");
            let mut rows = Vec::new();
            for (index, byte) in output.bytes().enumerate() {
                terminal.write(&[byte]).expect("written");
                let (from, read) = terminal.read(index + 1 == output.len()).expect("rows");
                rows.truncate(from);
                rows.extend(read);
            }
            assert_eq!(
                rows.iter().map(text).collect::<Vec<_>>(),
                expected,
                "{output:?} a byte at a time"
            );
        }
    }

    #[test]
    fn rows_printed_over_are_read_again() {
        let mut terminal = DiffTerminal::new(10, 4, true).expect("terminal");
        let mut read = |output: &str, done| {
            terminal.write(output.as_bytes()).expect("written");
            let (from, rows) = terminal.read(done).expect("rows");
            let rows: Vec<String> = rows.into_iter().map(|row| row.text).collect();
            (from, rows)
        };
        let record = record("1;c;3;;foo.txt");
        let all = |rows: &[&str]| rows.iter().map(|row| (*row).to_owned()).collect::<Vec<_>>();
        assert_eq!(
            read(&format!("one\ntwo\n{record}three\n"), false),
            (0, all(&["one", "two", "three"]))
        );
        assert_eq!(read("\x1b[2ATWO", false), (1, all(&[])));
        assert_eq!(read("\n\nfour", true), (1, all(&["TWO", "three", "four"])));
        let mut terminal = DiffTerminal::new(10, 4, true).expect("terminal");
        for _ in 0..200 {
            terminal
                .write(b"a row that wraps in the terminal\n")
                .expect("written");
            terminal.read(false).expect("rows");
        }
        terminal.write(b"\x1b[1AB").expect("written");
        let (from, rows) = terminal.read(true).expect("rows");
        assert_eq!(from, 199);
        assert_eq!(text(&rows[0]), "a row that wraps in the Berminal");
    }

    #[test]
    fn keeps_rows_whole_unless_they_are_to_wrap() {
        let mut terminal = DiffTerminal::new(10, 4, false).expect("terminal");
        terminal.write(b"+the quick brown fox\n").expect("written");
        let (_, rows) = terminal.read(true).expect("rows");
        assert_eq!(rows[0].height(), 1);
        let shown: String = rows[0].line(0).map(|(text, _)| text).collect();
        assert_eq!(shown, "+the quick brown fox");
    }

    #[test]
    fn cells_keep_their_colour_and_link() {
        let grid = grid(
            30,
            "\x1b[32m+add\x1b[0m \x1b]8;;lazygit-edit://foo.txt:3\x1b\\3\x1b]8;;\x1b\\\n",
        );
        let row = &grid[0];
        assert_eq!(text(row), "+add 3");
        let runs: Vec<_> = row
            .line(0)
            .map(|(text, format)| (text, format.style.is_default(), format.link.as_deref()))
            .collect();
        assert_eq!(
            runs,
            [
                ("+add", false, None),
                (" ", true, None),
                ("3", true, Some("lazygit-edit://foo.txt:3")),
            ]
        );
    }

    const IMAGE: &str = "\x1b_Ga=T,U=1,q=2,i=1;AAAA\x1b\\";

    fn images(output: &str) -> Vec<Image> {
        let mut terminal = DiffTerminal::new(20, 4, true).expect("terminal");
        terminal.write(output.as_bytes()).expect("written");
        terminal.take_images()
    }

    #[test]
    fn takes_an_image_once_all_of_it_has_arrived() {
        let start = "\x1b_Ga=T,U=1,f=100,i=258,c=2,r=1,m=1,q=2;AAAA\x1b\\";
        let end = "\x1b_Gm=0,q=2;BBBB\x1b\\";
        let mut terminal = DiffTerminal::new(20, 4, true).expect("terminal");
        terminal.write(start.as_bytes()).expect("written");
        assert_eq!(terminal.take_images(), []);
        terminal.write(end.as_bytes()).expect("written");
        let image = Image {
            id: 258,
            commands: [start, end].concat().into_bytes(),
        };
        assert_eq!(terminal.take_images(), [image]);
        assert_eq!(terminal.take_images(), []);
    }

    #[test]
    fn takes_an_image_wherever_its_output_is_split() {
        let output = format!("a{IMAGE}b\n");
        for at in 0..output.len() {
            let mut terminal = DiffTerminal::new(20, 4, true).expect("terminal");
            for part in [&output[..at], &output[at..]] {
                terminal.write(part.as_bytes()).expect("written");
            }
            assert_eq!(terminal.take_images().len(), 1, "split at {at}");
            assert_eq!(text(&terminal.read(true).expect("rows").1[0]), "ab");
        }
    }

    #[test]
    fn output_goes_on_after_a_graphics_command_that_is_too_long_or_cut_short() {
        let long = "A".repeat(2 * GRAPHICS_MAX_BYTES);
        for command in [
            format!("\x1b_Ga=T,U=1,q=2,i=1;{long}\x1b\\"),
            "\x1b_Ga=T,U=1,q=2,i=1;AAAA\x1b[m".into(),
        ] {
            let mut terminal = DiffTerminal::new(20, 4, true).expect("terminal");
            for part in format!("{command}b\n").as_bytes().chunks(1000) {
                terminal.write(part).expect("written");
            }
            assert_eq!(terminal.take_images(), []);
            assert_eq!(text(&terminal.read(true).expect("rows").1[0]), "b");
        }
    }

    #[test]
    fn reads_back_an_images_placeholders() {
        let cells = "\u{10EEEE}\u{305}\u{305}\u{10EEEE}\u{305}\u{30D}";
        let grid = grid(20, &format!("{IMAGE}\x1b[38;2;0;1;2m{cells}\x1b[39m|\n"));
        assert_eq!(grid.len(), 1);
        assert_eq!(text(&grid[0]), format!("{cells}|"));
        let (shown, format) = grid[0].line(0).next().expect("the cells");
        assert_eq!(shown, cells);
        assert!(
            matches!(format.style.fg_color, StyleColor::Rgb(id) if (id.r, id.g, id.b) == (0, 1, 2))
        );
    }

    #[test]
    fn passes_on_no_graphics_command_but_an_image_for_placeholders() {
        assert_eq!(images(IMAGE).len(), 1);
        let refused = [
            ("deletes images", "a=d,d=A,q=2;"),
            ("has the terminal read a file", "a=T,U=1,q=2,i=1,t=f;AAAA"),
            ("draws at the cursor", "a=T,q=2,i=1;AAAA"),
            ("is answered", "a=T,U=1,i=1;AAAA"),
            ("has no id", "a=T,U=1,q=2;AAAA"),
            ("continues nothing", "m=0,q=2;AAAA"),
            ("isn't base64", "a=T,U=1,q=2,i=1;\u{9c}AAAA"),
        ];
        for (why, command) in refused {
            assert_eq!(images(&format!("\x1b_G{command}\x1b\\")), [], "{why}");
        }
    }

    #[test]
    fn a_long_grapheme_cluster_is_read_whole() {
        let cluster = format!("e{}", "\u{301}".repeat(40));
        let grid = grid(20, &format!("{cluster}x\n"));
        assert_eq!(text(&grid[0]), format!("{cluster}x"));
    }

    #[test]
    fn wide_characters_take_one_cell() {
        let grid = grid(20, "a界b\n");
        assert_eq!(text(&grid[0]), "a界b");
    }
}

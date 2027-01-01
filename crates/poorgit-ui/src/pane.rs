//! A pane showing a diff: the rendering on screen, the one being read to replace it, and where
//! the view is in it.

use std::cell::OnceCell;
use std::collections::HashSet;
use std::ops::Range;
use std::sync::Arc;

use poorgit_core::{ShownDiff, Source};
use poorgit_diff::selection::{self, Blocks, Row as SelectRow, Selection};
use poorgit_diff::{DiffLine, HeadedRows};
use poorgit_git::DiffSide;
use poorgit_renderer::Update;
use poorgit_term::{Image, Row};
use unicode_width::UnicodeWidthStr;

use crate::app::{DiffRequest, Effect, Move};
use crate::diffstat;
use crate::restore::{Restored, Shown};
use crate::scrolling::{self, Scroll};
use crate::search::{Match, Search};

/// How many rows of the screen are read of a diff before the view nears them, so that one of
/// generated files doesn't take hundreds of megabytes.
const READ_AHEAD: usize = 100_000;

/// How many rows of the screen are read again of a diff whose files have changed before it takes the
/// place of the one shown, at most, so that an edit shows without a noticeable wait.
const READ_AGAIN: usize = 10_000;

/// The fewest rows a view has for a heading to stay at its top, so that it leaves room for the diff.
const PINNED_FROM: usize = 4;

/// A diff as its renderer has printed it so far.
#[derive(Debug)]
pub struct Rendering {
    pub diff: ShownDiff,
    /// The images that placeholder cells in its rows show.
    pub images: Vec<Image>,
    pub done: bool,
    /// The rows of the screen that the render has been asked to read.
    rows_wanted: usize,
    /// Where each row ends down the rendering, in rows of the screen: a wrapped one takes several.
    ends: Vec<usize>,
    /// What each row stands for, from the diff's lines.
    select_rows: OnceCell<Arc<[SelectRow]>>,
    /// Whether any of `select_rows` has an entity, asked for with every frame and key.
    has_entities: OnceCell<bool>,
    headed_rows: OnceCell<Vec<HeadedRows>>,
}

impl Rendering {
    pub fn diff_lines(&self) -> Arc<[Vec<DiffLine>]> {
        self.diff.lines().clone()
    }

    pub fn select_rows(&self) -> Arc<[SelectRow]> {
        self.select_rows
            .get_or_init(|| SelectRow::of_rendering(self.diff.lines()).into())
            .clone()
    }

    fn has_entities(&self) -> bool {
        *self
            .has_entities
            .get_or_init(|| selection::has_entities(&self.select_rows()))
    }

    /// The rows that `row` is among, if a row heads their entity.
    pub fn headed_at(&self, row: usize) -> Option<&HeadedRows> {
        let headed = self.headed_rows.get_or_init(|| {
            poorgit_diff::headed_rows(self.diff.rows().iter().map(|row| row.records.as_slice()))
        });
        let index = headed.partition_point(|headed| headed.rows.end <= row);
        (headed.get(index)).filter(|headed| headed.rows.contains(&row))
    }

    /// The runs of rows `selection` covers: a unit's rows can lie apart, around another's.
    pub fn selected_runs(&self, selection: Selection) -> Vec<Range<usize>> {
        selection.runs(&self.select_rows())
    }

    /// The diff lines `selection` covers.
    pub fn selected_lines(&self, selection: Selection) -> impl Iterator<Item = &DiffLine> {
        selection.lines(&self.select_rows(), self.diff.lines())
    }

    /// The rows of the screen the rendering takes.
    pub fn height(&self) -> usize {
        self.ends.last().copied().unwrap_or(0)
    }

    /// The row of the screen `row` starts on, from the top of the rendering.
    pub fn top(&self, row: usize) -> usize {
        match row.checked_sub(1) {
            Some(above) => self.ends.get(above).copied().unwrap_or(self.height()),
            None => 0,
        }
    }

    /// The rows of the screen that `rows` take, from the top of the rendering.
    pub fn screen_rows(&self, rows: Range<usize>) -> Range<usize> {
        self.top(rows.start)..self.top(rows.end)
    }

    /// The row on `screen_row`, from the top of the rendering.
    pub fn row_at(&self, screen_row: usize) -> Option<usize> {
        let row = self.ends.partition_point(|&end| end <= screen_row);
        (row < self.diff.rows().len()).then_some(row)
    }

    /// The row on `screen_row`, and which of its lines that is.
    fn line_at(&self, screen_row: usize) -> Option<(usize, usize)> {
        let row = self.row_at(screen_row)?;
        Some((row, screen_row - self.top(row)))
    }

    /// The row heading the entity at the top of a view `page` rows tall at `offset`, if it has
    /// scrolled off. It is shown over the view's first row.
    fn pinned_heading(&self, offset: usize, page: usize) -> Option<usize> {
        if page < PINNED_FROM {
            return None;
        }
        let row = self.row_at(offset)?;
        let heading = self.headed_at(row)?.heading;
        (heading < row).then_some(heading)
    }

    /// The offset that has `screen_row` at the top of a view `page` rows tall, below any heading
    /// pinned there.
    pub fn offset_at_top(&self, screen_row: usize, page: usize) -> usize {
        screen_row - usize::from(self.pinned_heading(screen_row, page).is_some())
    }

    /// The rows on screen in a view `page` rows tall at `offset`, but for a pinned heading and
    /// what is under it.
    pub fn visible_rows(&self, offset: usize, page: usize) -> Range<usize> {
        let covered = usize::from(self.pinned_heading(offset, page).is_some());
        let end = |screen_row| {
            self.row_at(screen_row)
                .map_or(self.diff.rows().len(), |row| row + 1)
        };
        self.row_at(offset + covered)
            .unwrap_or(self.diff.rows().len())..end((offset + page).saturating_sub(1))
    }
}

/// The main window's two panes: the unstaged side of a file's diff above, the staged side below.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PaneId {
    Main,
    Secondary,
}

impl PaneId {
    pub const ALL: [Self; 2] = [Self::Main, Self::Secondary];

    pub fn other(self) -> Self {
        match self {
            Self::Main => Self::Secondary,
            Self::Secondary => Self::Main,
        }
    }

    /// The side of the working tree's diff that it shows.
    pub fn side(self) -> DiffSide {
        match self {
            Self::Main => DiffSide::Unstaged,
            Self::Secondary => DiffSide::Staged,
        }
    }
}

#[derive(Debug)]
pub struct DiffPane {
    id: PaneId,
    shown: Option<Rendering>,
    /// An update for anything but `shown` or this is stale.
    pending: Option<Pending>,
    /// The pane says it is loading, in place of content it no longer shows.
    loading: bool,
    /// The first visible row, counting a wrapped one as many times as the rows of the screen it
    /// takes.
    offset: usize,
    /// How many columns the view is scrolled sideways, while the pane has focus.
    left: usize,
    /// The selected rows, drawn while the pane has focus. `None` until it is focused, and in a
    /// diff with nothing to select.
    selection: Option<Selection>,
    /// A move that waits for the rest of the rendering to arrive, such as `gotoBottom`.
    once_read: Option<Move>,
    /// How many renderings have replaced the one shown, to tell when one has.
    swaps: u64,
    /// The diffstat entry of a file to scroll to once the whole rendering is read.
    jump_to: Option<String>,
    search: Option<Search>,
}

/// Where a pane was, to go back to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Place {
    offset: usize,
    selection: Option<Selection>,
    /// Its rows are those of this rendering.
    swaps: u64,
}

/// A rendering being read off-screen, until it has enough rows to replace the pane's without
/// flashing.
#[derive(Debug)]
struct Pending {
    rendering: Rendering,
    /// Whether it is shown from the top without the selection, though it is of the same content.
    starts_over: bool,
    /// How many rows of the screen to read before it is shown, wherever the view is, for the
    /// scrollbar not to jump.
    shown_from: usize,
    /// What to render next if the files may have changed since it started. It is shown all the same
    /// first: starting over each time would never show files that keep changing.
    next: Option<DiffRequest>,
}

/// What a pending rendering is ready for.
enum Progress {
    /// Replacing the one on screen, at `offset`, with the restore's `selection` if it has one.
    Show {
        offset: usize,
        selection: Option<Selection>,
    },
    /// Reading this many rows, to find where to put the view.
    Read(usize),
    Wait,
}

impl DiffPane {
    pub fn new(id: PaneId) -> Self {
        Self {
            id,
            shown: None,
            pending: None,
            loading: false,
            offset: 0,
            left: 0,
            selection: None,
            once_read: None,
            swaps: 0,
            jump_to: None,
            search: None,
        }
    }

    pub fn shown(&self) -> Option<&Rendering> {
        self.shown.as_ref()
    }

    /// Whether the pane says it is loading, in place of content it no longer shows.
    pub fn is_loading(&self) -> bool {
        self.loading
    }

    /// The first row of the screen in view.
    pub fn offset(&self) -> usize {
        self.offset
    }

    /// How many columns the view is scrolled sideways.
    pub fn left(&self) -> usize {
        self.left
    }

    pub fn selection(&self) -> Option<Selection> {
        self.selection
    }

    pub fn search(&self) -> Option<&Search> {
        self.search.as_ref()
    }

    /// How many renderings have replaced the one shown, to tell when one has.
    pub fn swaps(&self) -> u64 {
        self.swaps
    }

    /// Renders `request` to show in a view `page` rows tall, unless it is being rendered already.
    pub fn render(&mut self, request: DiffRequest, page: usize) -> Vec<Effect> {
        if let Some(pending) = &mut self.pending
            && pending.rendering.diff.request.same_but_version(&request)
        {
            if pending.next.is_some() || pending.rendering.diff.request != request {
                pending.next = Some(request);
            }
            return vec![];
        }
        if !(self.latest_request()).is_some_and(|it| it.same_content(&request)) {
            self.once_read = None;
        }
        // Another render has stopped that of the diff shown, which then can't be read any further.
        let is_whole = |shown: &Rendering| shown.done || self.pending.is_none();
        if request.is_settled()
            && self
                .shown
                .as_ref()
                .is_some_and(|shown| shown.diff.request == request && is_whole(shown))
        {
            self.loading = false;
            return self
                .pending
                .take()
                .map(|_| Effect::StopRender(self.id))
                .into_iter()
                .collect();
        }
        let is_shown =
            (self.shown.as_ref()).is_some_and(|shown| shown.diff.request.same_content(&request));
        let offset = if is_shown { self.offset } else { 0 };
        self.start(request, offset + 2 * page)
    }

    /// The repository may have changed, and with it what the render under way is of, where its
    /// request can't say so.
    pub fn refreshed(&mut self) {
        if let Some(pending) = &mut self.pending
            && !pending.rendering.diff.request.is_settled()
        {
            pending.next = Some(pending.rendering.diff.request.clone());
        }
    }

    /// Renders the diff again now that the order of its files is known, unless it is being read:
    /// that would move what is on screen. `initial` is the selection the pane takes focus with.
    pub fn order_ready(&mut self, initial: Option<Selection>, page: usize) -> Vec<Effect> {
        let is_untouched = self.offset == 0
            && (self.selection.is_none() || self.selection == initial)
            && self.search.is_none()
            && self.once_read.is_none()
            && self.jump_to.is_none();
        match self
            .latest_request()
            .filter(|request| is_untouched && request.in_order)
        {
            Some(request) => {
                let effects = self.start(request.clone(), 2 * page);
                if let Some(pending) = &mut self.pending {
                    pending.starts_over = true;
                }
                effects
            }
            None => vec![],
        }
    }

    fn start(&mut self, request: DiffRequest, rows_wanted: usize) -> Vec<Effect> {
        // Another layout can take long, and one with no version renders on each refresh, so both show
        // as soon as they can.
        let shown_from = (self.shown.as_ref())
            .filter(|shown| {
                request.version.is_some() && shown.diff.request.same_but_version(&request)
            })
            .map_or(0, |shown| shown.height().min(READ_AGAIN));
        let rows_wanted = rows_wanted.max(shown_from);
        self.pending = Some(Pending {
            rendering: Rendering {
                diff: ShownDiff::new(request.clone(), None),
                images: Vec::new(),
                done: false,
                rows_wanted,
                ends: Vec::new(),
                select_rows: OnceCell::new(),
                has_entities: OnceCell::new(),
                headed_rows: OnceCell::new(),
            },
            starts_over: false,
            shown_from,
            next: None,
        });
        vec![Effect::Render {
            pane: self.id,
            request,
            rows_wanted,
        }]
    }

    /// Shows nothing, stopping the render under way.
    pub fn clear(&mut self) -> Vec<Effect> {
        self.shown = None;
        self.find_matches(0);
        self.selection = None;
        self.loading = false;
        if self.pending.take().is_some() {
            vec![Effect::StopRender(self.id)]
        } else {
            vec![]
        }
    }

    pub fn pending_request(&self) -> Option<&DiffRequest> {
        self.pending
            .as_ref()
            .map(|pending| &pending.rendering.diff.request)
    }

    /// What the pane shows, or is about to.
    pub fn latest_request(&self) -> Option<&DiffRequest> {
        let shown = self.shown.as_ref().map(|shown| &shown.diff.request);
        self.pending_request().or(shown)
    }

    /// `swaps` as it is until the diff last asked for is shown: one more than now if a render
    /// that is outdated is shown first, and one less if the working tree's is shown already. That
    /// of a commit may be about to give way to another commit's.
    pub fn swaps_before_latest(&self) -> u64 {
        let shows_files = || {
            (self.shown.as_ref())
                .is_some_and(|shown| matches!(shown.diff.request.source, Source::Side(_)))
        };
        match &self.pending {
            Some(pending) => self.swaps + u64::from(pending.next.is_some()),
            None if shows_files() => self.swaps.saturating_sub(1),
            None => self.swaps,
        }
    }

    /// Whether the whole of the diff to show is read, with no other about to replace it.
    pub fn is_read(&self) -> bool {
        self.shown.as_ref().is_some_and(|shown| {
            let pending = self.pending_request();
            shown.done && pending.is_none_or(|pending| pending.same_content(&shown.diff.request))
        })
    }

    /// A render has been running long enough to say it is loading.
    pub fn render_slow(&mut self, request: &DiffRequest) {
        let new_content = self.pending_request() == Some(request)
            && !self
                .shown
                .as_ref()
                .is_some_and(|shown| shown.diff.request.same_content(request));
        // A re-render of what is shown keeps showing it, rather than flashing a message.
        if new_content {
            self.shown = None;
            self.find_matches(0);
            self.loading = true;
        }
    }

    /// Says that it is loading, as what it is to show still has to be fetched.
    pub fn say_loading(&mut self) {
        self.loading = true;
    }

    pub fn render_failed(&mut self, request: &DiffRequest) {
        if self.pending_request() == Some(request) {
            self.pending = None;
            self.loading = false;
        }
    }

    /// More of the rendering of `request`, in a view `page` rows tall.
    pub fn rendered(&mut self, request: &DiffRequest, update: Update, page: usize) -> Vec<Effect> {
        let same_content = self
            .shown
            .as_ref()
            .is_some_and(|shown| shown.diff.request.same_content(request))
            && !self.pending.as_ref().is_some_and(|it| it.starts_over);
        let top = self
            .shown
            .as_ref()
            .filter(|_| same_content)
            .and_then(|shown| shown.line_at(self.offset))
            .unwrap_or_default();
        let mut changed_from = update.from;
        let mut next = None;
        if let Some(pending) = self
            .pending
            .as_mut()
            .filter(|pending| &pending.rendering.diff.request == request)
        {
            apply(&mut pending.rendering, update);
            let shown = (self.shown.as_ref())
                .filter(|_| same_content)
                .map(|rendering| Shown {
                    rendering,
                    offset: self.offset,
                    page,
                    selection: self.selection,
                })
                .filter(|shown| shown.has_place_in(&pending.rendering.diff.request));
            match pending.progress(page, shown, top) {
                Progress::Show { offset, selection } => {
                    next = pending.next.take();
                    self.shown = self.pending.take().map(|pending| pending.rendering);
                    changed_from = 0;
                    self.swaps += 1;
                    self.offset = offset;
                    if !same_content {
                        self.left = 0;
                        // Only a search is of the diff to come, not of the one it replaces.
                        self.once_read = (self.once_read).filter(|to| matches!(to, Move::Match(_)));
                    }
                    if selection.is_some() {
                        self.selection = selection;
                    }
                    // Another diff's selection means nothing in this one.
                    let len = self
                        .shown
                        .as_ref()
                        .map_or(0, |shown| shown.diff.rows().len());
                    self.selection = self
                        .selection
                        .filter(|_| same_content)
                        .map(|selection| selection::clamp_to(selection, len));
                    self.loading = false;
                    self.clamp_offset();
                }
                Progress::Read(rows) => {
                    return vec![Effect::ReadRender {
                        pane: self.id,
                        rows,
                    }];
                }
                Progress::Wait => {}
            }
        } else if let Some(shown) = self
            .shown
            .as_mut()
            .filter(|shown| &shown.diff.request == request)
        {
            apply(shown, update);
        } else {
            return vec![];
        }
        self.take_in_rest();
        self.clamp_left();
        self.find_matches(changed_from);
        if let Some(next) = next {
            return self.start(next, self.offset + 2 * page);
        }
        // All of its matches are counted.
        let unread = self.shown.as_ref().is_some_and(|shown| !shown.done);
        if self.search.is_some() && unread {
            vec![self.read_all()]
        } else {
            vec![]
        }
    }

    /// Selects the rest of a selected block, looked for only as each batch asked for arrives, so
    /// that a long diff isn't searched once per update.
    fn take_in_rest(&mut self) {
        if let (Some(selection), Some(shown)) = (&mut self.selection, &self.shown)
            && (shown.done || shown.height() >= shown.rows_wanted)
        {
            *selection = selection::take_in_rest(*selection, &shown.select_rows(), shown.done);
        }
    }

    /// Whether a block is selected that may go on past the last row read.
    pub fn selects_unread(&self) -> bool {
        let (Some(selection), Some(shown)) = (self.selection, &self.shown) else {
            return false;
        };
        selection.may_go_on(shown.diff.rows().len(), shown.done)
    }

    /// Searches for `text`, or ends the search.
    pub fn set_search(&mut self, text: Option<&str>) {
        self.search = text.map(Search::new);
        self.once_read = None;
        self.find_matches(0);
    }

    /// Ends the search, leaving a move that waits to.
    pub fn end_search(&mut self) {
        self.search = None;
    }

    /// Finds what is searched for in the rendering shown, which changed from row `from` on.
    fn find_matches(&mut self, from: usize) {
        if let Some(search) = &mut self.search {
            let rows = self.shown.iter().flat_map(|shown| shown.diff.rows());
            search.find_occurrences(from, rows.map(|row| row.text.as_str()));
        }
    }

    pub fn read_all(&mut self) -> Effect {
        self.read_until(usize::MAX)
    }

    /// Asks for the latest rendering to be read until it has `rows` rows, or to its end.
    fn read_until(&mut self, rows: usize) -> Effect {
        let pending = self.pending.as_mut().map(|pending| &mut pending.rendering);
        if let Some(rendering) = pending.or(self.shown.as_mut()) {
            rendering.rows_wanted = rendering.rows_wanted.max(rows);
        }
        Effect::ReadRender {
            pane: self.id,
            rows,
        }
    }

    /// Does `to` once the rest of the rendering has arrived.
    pub fn move_once_read(&mut self, to: Move) -> Effect {
        self.once_read = Some(to);
        self.read_all()
    }

    pub fn take_awaited_move(&mut self) -> Option<Move> {
        self.once_read.take()
    }

    /// Goes to a match once the diff is read to the end, in a view `page` rows tall and `columns`
    /// wide.
    pub fn go_to_match(
        &mut self,
        to: Match,
        page: usize,
        columns: Option<usize>,
        wrap_diffs: bool,
    ) -> Vec<Effect> {
        if !self.is_read() {
            return vec![self.move_once_read(Move::Match(to))];
        }
        self.once_read = None;
        let wraps = (self.shown.as_ref()).is_some_and(|it| it.diff.request.wraps(wrap_diffs));
        self.select_match(to, page, columns.filter(|_| !wraps))
    }

    /// Selects the line of a match in a view `page` rows tall, and shows it unless it is on
    /// screen already, sideways too if lines run on past a view `columns` wide.
    fn select_match(&mut self, to: Match, page: usize, columns: Option<usize>) -> Vec<Effect> {
        let top = (self.visible_rows(page).next()).filter(|_| to == Match::Nearest);
        let cursor = self.selection.map(|selection| selection.cursor).or(top);
        let (Some(search), Some(shown)) = (&mut self.search, &self.shown) else {
            return vec![];
        };
        let Some((row, nth)) = search.go(to, cursor) else {
            return vec![];
        };
        if self.selection.is_some() {
            self.selection = Some(Selection::line(row));
        }
        let Some((text, lines)) = (shown.diff.rows().get(row)).map(|row| (&*row.text, &row.lines))
        else {
            return vec![];
        };
        let Some(found) = search.occurrences(text).into_iter().nth(nth) else {
            return vec![];
        };
        // A row may be wrapped over more lines than the view has.
        let top = shown.top(row);
        let first = top + lines.partition_point(|line| line.end <= found.start);
        let end = top + lines.partition_point(|line| line.start < found.end);
        self.offset = scrolling::centre_into_view(
            self.offset,
            page,
            shown.height(),
            first..end.max(first + 1),
        );
        if let Some(columns) = columns {
            let start = text.get(..found.start).map_or(0, str::width);
            let end = text.get(..found.end).map_or(0, str::width);
            // As gocui, a third of the way across, unless it shows without scrolling.
            if start < self.left || end > self.left + columns {
                self.left = if end <= columns {
                    0
                } else {
                    start.saturating_sub(columns / 3)
                };
            }
        }
        self.uncover(first, page);
        self.read_more(page)
    }

    pub fn scroll_to_start_of_lines(&mut self) {
        self.left = 0;
    }

    /// Scrolls sideways to what `scroll` makes of the columns scrolled by, unless lines wrap.
    pub fn scroll_sideways(&mut self, wrap_diffs: bool, scroll: impl FnOnce(usize) -> usize) {
        if (self.shown.as_ref()).is_some_and(|shown| !shown.diff.request.wraps(wrap_diffs)) {
            self.left = scroll(self.left);
            self.clamp_left();
        }
    }

    /// Keeps the view from scrolling sideways past the end of the widest row, once all are read.
    fn clamp_left(&mut self) {
        if self.left > 0
            && let Some(shown) = self.shown.as_ref().filter(|shown| shown.done)
        {
            let widest = shown.diff.rows().iter().map(|row| row.text.width()).max();
            let last = widest
                .unwrap_or(0)
                .saturating_sub(shown.diff.request.columns.into());
            self.left = self.left.min(last);
        }
    }

    /// Scrolls a view `page` rows tall, giving up a move that waits.
    pub fn scroll(&mut self, scroll: Scroll, page: usize) -> Vec<Effect> {
        self.once_read = None;
        match scroll {
            Scroll::Up(rows) => {
                self.scroll_up(rows);
                vec![]
            }
            Scroll::Down(rows) => self.scroll_down(rows, page),
        }
    }

    fn scroll_up(&mut self, rows: usize) {
        self.offset = self.offset.saturating_sub(rows);
    }

    /// Scrolls down `rows` in a view `page` rows tall, reading further into the rendering as the
    /// view nears the end of what is read.
    fn scroll_down(&mut self, rows: usize, page: usize) -> Vec<Effect> {
        self.offset += rows;
        self.clamp_offset();
        self.read_more(page)
    }

    /// Reads further into the rendering as the view, `page` rows tall, nears the end of what is
    /// read, for the rest of the selected block, or so that the scrollbar shows how long the diff
    /// is. The rest is read in batches, for `take_in_rest` to look at each.
    pub fn read_more(&mut self, page: usize) -> Vec<Effect> {
        let Some(shown) = (self.shown.as_ref()).filter(|shown| !shown.done) else {
            return vec![];
        };
        let height = shown.height();
        // One that isn't settled is rendered again on each refresh, which would have the scrollbar
        // start over.
        let reads_ahead = shown.diff.request.is_settled() && height < READ_AHEAD;
        if let Some(pending) = self.pending_request() {
            // What is shown is read no further once another render has taken its place.
            let runs_out =
                pending.same_content(&shown.diff.request) && self.offset + 2 * page > height;
            let wanted = self.offset + 3 * page;
            if runs_out && !self.is_asked_for(wanted) {
                vec![self.read_until(wanted)]
            } else {
                vec![]
            }
        } else if (reads_ahead || self.selects_unread()) && height >= shown.rows_wanted {
            vec![self.read_until((2 * height).max(self.offset + 3 * page))]
        } else if self.offset + 2 * page > height {
            vec![self.read_until(self.offset + 3 * page)]
        } else {
            vec![]
        }
    }

    /// Whether the render under way is to read `rows` rows already.
    fn is_asked_for(&self, rows: usize) -> bool {
        (self.pending.as_ref()).is_some_and(|pending| pending.rendering.rows_wanted >= rows)
    }

    /// What each row of the rendering shown stands for, as far as selecting goes.
    pub fn select_rows(&self) -> Arc<[SelectRow]> {
        self.shown
            .as_ref()
            .map_or_else(|| Arc::new([]), Rendering::select_rows)
    }

    /// Whether the renderer states the entities of the rendering shown.
    pub fn has_entities(&self) -> bool {
        self.shown.as_ref().is_some_and(Rendering::has_entities)
    }

    /// The row heading the entity at the top of a view `page` rows tall, if it has scrolled off.
    pub fn pinned_heading(&self, page: usize) -> Option<usize> {
        self.shown.as_ref()?.pinned_heading(self.offset, page)
    }

    /// Scrolls up from `screen_row` of the rendering if a pinned heading covers it.
    fn uncover(&mut self, screen_row: usize, page: usize) {
        if let Some(shown) = (self.shown.as_ref()).filter(|_| self.offset == screen_row) {
            self.offset = shown.offset_at_top(screen_row, page);
        }
    }

    /// The row of the rendering on `screen_row` of a view `page` rows tall, and which of its lines
    /// that is.
    fn index_at(&self, screen_row: usize, page: usize) -> Option<(usize, usize)> {
        match self.pinned_heading(page).filter(|_| screen_row == 0) {
            Some(heading) => Some((heading, 0)),
            None => self.shown.as_ref()?.line_at(self.offset + screen_row),
        }
    }

    /// The row of the rendering on `screen_row` of a view `page` rows tall.
    pub fn row_at(&self, screen_row: usize, page: usize) -> Option<usize> {
        self.index_at(screen_row, page).map(|(row, _)| row)
    }

    /// As `row_at`, with which of the row's lines is there.
    pub fn line_at(&self, screen_row: usize, page: usize) -> Option<(&Row, usize)> {
        let (row, line) = self.index_at(screen_row, page)?;
        Some((self.shown.as_ref()?.diff.rows().get(row)?, line))
    }

    /// The rows of the rendering on screen in a view `page` rows tall.
    pub fn visible_rows(&self, page: usize) -> Range<usize> {
        self.shown
            .as_ref()
            .map_or(0..0, |shown| shown.visible_rows(self.offset, page))
    }

    /// How many rows of the rendering to move on by from `row` for a view `page` rows tall to
    /// show what follows it, or what comes before it.
    fn rows_paged(&self, row: usize, page: usize, down: bool) -> isize {
        let Some(shown) = &self.shown else {
            return 0;
        };
        let to = if down {
            let below = shown.offset_at_top(shown.top(row + 1), page) + page;
            let whole = shown.ends.partition_point(|&end| end <= below);
            whole.saturating_sub(1).max(row + 1)
        } else {
            let above = shown.top(row).saturating_sub(page);
            let whole = (0..row).find(|&row| {
                let top = shown.top(row);
                top >= above && shown.offset_at_top(top, page) >= above
            });
            whole.unwrap_or(row.saturating_sub(1))
        };
        to.cast_signed() - row.cast_signed()
    }

    /// The offset a page on from `offset` through the selected row, if it is taller than a view
    /// `page` rows tall and goes on that way.
    fn offset_paged(&self, offset: usize, page: usize, down: bool) -> Option<usize> {
        let cursor = self.selection?.cursor;
        let shown = self.shown.as_ref()?;
        let row = shown.screen_rows(cursor..cursor + 1);
        let start = shown.offset_at_top(row.start, page);
        let last = row.end.checked_sub(page).filter(|&last| last > start)?;
        if down {
            let next = shown.offset_at_top(offset + page, page);
            Some(next.clamp(start, last)).filter(|&paged| paged > offset)
        } else {
            let covered = offset - shown.offset_at_top(offset, page);
            let previous = (offset + covered).saturating_sub(page);
            Some(previous.clamp(start, last)).filter(|&paged| paged < offset)
        }
    }

    /// The rows of the screen that the selected block takes, up to the next block and with any
    /// heading pinned over it, if they are more than a view `page` rows tall shows.
    fn tall_block(&self, page: usize) -> Option<Range<usize>> {
        let shown = self.shown.as_ref()?;
        let rows = selection::rows_to_read(self.selection?, &shown.select_rows())?;
        let rows = shown.screen_rows(rows);
        Some(shown.offset_at_top(rows.start, page)..rows.end).filter(|rows| rows.len() > page)
    }

    /// The `tall_block`, if a view `page` rows tall shows some of it.
    fn tall_block_in_view(&self, page: usize) -> Option<Range<usize>> {
        self.tall_block(page)
            .filter(|block| block.start < self.offset + page && block.end > self.offset)
    }

    /// Scrolls half a view on through the selected block, if it goes on that way past a view `page`
    /// rows tall that shows some of it, and says whether it did.
    fn read_through_block(&mut self, page: usize, down: bool) -> bool {
        let Some(block) = self.tall_block_in_view(page) else {
            return false;
        };
        let half = (page / 2).max(1);
        let offset = if down {
            (self.offset + half).min(block.end - page).max(self.offset)
        } else {
            (self.offset.saturating_sub(half))
                .max(block.start)
                .min(self.offset)
        };
        if offset == self.offset {
            return false;
        }
        self.offset = offset;
        true
    }

    /// Shows the end of the selected block, to read up from, if a view `page` rows tall can't show
    /// all of it.
    fn show_end_of_tall_block(&mut self, page: usize) {
        if let Some(block) = self.tall_block(page) {
            self.offset = block.end - page;
        }
    }

    /// Selects `selection`, a step from the one before, in a view `page` rows tall, keeping
    /// `scroll_off` rows beyond it in view.
    fn step(
        &mut self,
        selection: Selection,
        page: usize,
        scroll_off: Option<usize>,
    ) -> Vec<Effect> {
        let (Some(shown), Some(before)) = (&self.shown, self.selection) else {
            return self.select(selection, page);
        };
        // Fitting a tall block in view goes to its start, away from the end that was read to.
        if selection == before && self.tall_block_in_view(page).is_some() {
            return self.read_more(page);
        }
        if let Some(after) = selection.rows_moved(Some(before)) {
            let before = if selection.selects_blocks() {
                before.rows()
            } else {
                before.cursor..before.cursor + 1
            };
            let after = shown.screen_rows(after);
            let top = after.start;
            self.offset = scrolling::step_into_view(
                self.offset,
                page,
                shown.height(),
                shown.screen_rows(before),
                after,
                scroll_off,
            );
            self.uncover(top, page);
        }
        self.selection = Some(selection);
        self.read_more(page)
    }

    /// Selects `selection`, bringing it into a view `page` rows tall.
    pub fn select(&mut self, selection: Selection, page: usize) -> Vec<Effect> {
        let before = self.selection.replace(selection);
        if let Some(shown) = &self.shown
            && let Some(rows) = selection.rows_moved(before)
        {
            let rows = shown.screen_rows(rows);
            let top = rows.start;
            self.offset = scrolling::scroll_into_view(self.offset, page, rows);
            self.uncover(top, page);
        }
        self.read_more(page)
    }

    /// Selects `selection` as the pane takes focus, or nothing.
    pub fn start_selection(&mut self, selection: Option<Selection>) {
        self.once_read = None;
        self.selection = selection;
    }

    /// Selects hunks as another pane does, where the user has asked it to.
    pub fn carry_hunk_mode(&mut self, blocks: Blocks) {
        if let Some(selection) = self.selection {
            let rows = self.select_rows();
            self.selection = Some(selection::carry_hunk_mode(selection, &rows, blocks));
        }
    }

    /// Goes from a range or hunk back to a line, if one is selected, and says whether it did.
    pub fn leave_selection(&mut self) -> bool {
        let escaped = self.selection.and_then(selection::escape);
        self.selection = escaped.or(self.selection);
        escaped.is_some()
    }

    /// The selection, and the rendering it is in.
    pub fn selected(&self) -> Option<(Selection, &Rendering)> {
        Some((self.selection?, self.shown.as_ref()?))
    }

    /// What `change` makes of the selection, if there is one, as the user moves it.
    fn changed_selection(
        &mut self,
        change: impl FnOnce(Selection, &[SelectRow]) -> Selection,
    ) -> Option<Selection> {
        let selection = self.selection?;
        self.once_read = None;
        Some(change(selection, &self.select_rows()))
    }

    /// Changes the selection, if there is one, and brings it into a view `page` rows tall.
    pub fn move_selection(
        &mut self,
        page: usize,
        change: impl FnOnce(Selection, &[SelectRow]) -> Selection,
    ) -> Vec<Effect> {
        match self.changed_selection(change) {
            Some(selection) => self.select(selection, page),
            None => vec![],
        }
    }

    /// Changes the selection, if there is one, by a step, and scrolls with it.
    fn step_selection(
        &mut self,
        page: usize,
        scroll_off: Option<usize>,
        change: impl FnOnce(Selection, &[SelectRow]) -> Selection,
    ) -> Vec<Effect> {
        match self.changed_selection(change) {
            Some(selection) => self.step(selection, page, scroll_off),
            None => vec![],
        }
    }

    /// Steps to the next line or block, or the one before, once the rest of a block too tall for
    /// the view has been scrolled through.
    pub fn step_through(
        &mut self,
        down: bool,
        page: usize,
        scroll_off: Option<usize>,
    ) -> Vec<Effect> {
        if self.read_through_block(page, down) {
            self.once_read = None;
            return self.read_more(page);
        }
        let before = self.selection;
        let by = if down { 1 } else { -1 };
        let effects = self.step_selection(page, scroll_off, |selection, rows| {
            selection::step(selection, rows, by)
        });
        if !down && self.selection != before {
            self.show_end_of_tall_block(page);
        }
        effects
    }

    /// Selects the change with `ordinal`, or the last, and brings it into view.
    pub fn select_change(
        &mut self,
        ordinal: usize,
        mode: selection::Mode,
        page: usize,
    ) -> Vec<Effect> {
        match selection::at_change(&self.select_rows(), ordinal, mode) {
            Some(selection) => self.select(selection, page),
            None => {
                self.selection = None;
                self.read_more(page)
            }
        }
    }

    /// Selects the change after those selected, which are still there.
    pub fn select_past_selection(&mut self, page: usize) -> Vec<Effect> {
        let Some(selection) = self.selection else {
            return vec![];
        };
        let (ordinal, mode) = self.change_at(selection, selection.rows().end);
        self.select_change(ordinal, mode, page)
    }

    /// The place among the changes of row `row`, and the mode that `selection` carries on in there.
    pub fn change_at(&self, selection: Selection, row: usize) -> (usize, selection::Mode) {
        let mode = selection.carried_mode();
        let ordinal = selection::change_ordinal(&self.select_rows(), row, mode);
        (ordinal, mode)
    }

    /// Moves the selection, or the view where there is nothing to select, in a view `page` rows
    /// tall.
    pub fn navigate(&mut self, to: Move, page: usize, scroll_off: Option<usize>) -> Vec<Effect> {
        let before = self.selection;
        let mut effects = match to {
            _ if before.is_none() => self.scroll_unselectable(to, page),
            Move::PrevPage => self.page_selection(false, page),
            Move::NextPage => self.page_selection(true, page),
            Move::PrevFile => self.go_to_file(false, page),
            Move::NextFile => self.go_to_file(true, page),
            Move::ExtendUp | Move::ExtendDown => {
                let by = if to == Move::ExtendDown { 1 } else { -1 };
                self.step_selection(page, scroll_off, |selection, rows| {
                    selection::extend(selection, rows, by)
                })
            }
            Move::PrevHunk | Move::NextHunk => {
                let forward = to == Move::NextHunk;
                self.step_selection(page, scroll_off, |selection, rows| {
                    selection::next_hunk(selection, rows, forward)
                })
            }
            _ => self.move_selection(page, |selection, rows| match to {
                Move::ToggleHunk => selection::toggle_hunk(selection, rows),
                Move::ToggleRange => selection::toggle_range(selection),
                Move::Top => selection::jump(selection, rows, false),
                Move::Bottom => selection::jump(selection, rows, true),
                _ => selection,
            }),
        };
        let reading = self.shown.as_ref().is_some_and(|shown| !shown.done);
        // As the fork's `navigate`: going down to what isn't found yet reads the rest of the
        // diff and looks again, rather than concluding there is none.
        let waits = match to {
            Move::Bottom => true,
            Move::NextHunk | Move::NextFile => before.is_some() && self.selection == before,
            _ => false,
        };
        if waits && reading {
            effects.push(self.move_once_read(to));
        }
        effects
    }

    /// Moves the view over a diff with nothing to select, as `to` would move the selection.
    fn scroll_unselectable(&mut self, to: Move, page: usize) -> Vec<Effect> {
        self.once_read = None;
        let height = self.shown.as_ref().map_or(0, Rendering::height);
        let last = height.saturating_sub(page);
        match to {
            Move::PrevPage => self.scroll_up((page - 1).max(1)),
            Move::NextPage if self.offset < last => {
                self.offset = (self.offset + (page - 1).max(1)).min(last);
                return self.read_more(page);
            }
            Move::Top => self.offset = 0,
            Move::Bottom => self.offset = last,
            _ => {}
        }
        vec![]
    }

    /// Moves the selection by a page, through a line taller than the view before going on from it.
    fn page_selection(&mut self, down: bool, page: usize) -> Vec<Effect> {
        let Some(before) = self.selection else {
            return vec![];
        };
        let offset = self.offset;
        if let Some(paged) = self.offset_paged(offset, page, down) {
            self.offset = paged;
            self.once_read = None;
            return self.read_more(page);
        }
        let by = self.rows_paged(before.cursor, page, down);
        let effects =
            self.move_selection(page, |selection, rows| selection::page(selection, rows, by));
        // Up to a tall line, its end comes first.
        if !down && let Some(paged) = self.offset_paged(offset, page, down) {
            self.offset = paged;
        }
        effects
    }

    /// Selects the start of the file after or before the selected one, as the fork's `nextFile`
    /// and `prevFile`, bringing the file to the top unless it is in view already.
    fn go_to_file(&mut self, forward: bool, page: usize) -> Vec<Effect> {
        let Some(selection) = self.selection else {
            return vec![];
        };
        let rows = self.select_rows();
        let Some(start) = selection::file_start(&rows, selection.cursor, forward) else {
            return vec![];
        };
        if let Some(shown) = &self.shown {
            let top = shown.top(start);
            if !(self.offset..self.offset + page).contains(&top) {
                self.offset = top.min(shown.height().saturating_sub(page));
            }
        }
        self.left = 0;
        self.once_read = None;
        // In hunk mode the file's first change may be further down than the page.
        self.select(selection::at_file(selection, &rows, start), page)
    }

    /// Selects `row`, or the hunk it is in, if the diff has anything to select, and says whether
    /// it has. Scrolls to a heading clicked where it is pinned over its rows.
    pub fn click(&mut self, row: usize, hunks: bool, was_focused: bool, page: usize) -> bool {
        let selects = self.selection.is_some();
        if selects {
            let prior = self.selection.filter(|_| was_focused);
            self.selection = Some(selection::click(prior, &self.select_rows(), row, hunks));
        }
        if self.pinned_heading(page) == Some(row) {
            self.scroll_to(row);
        }
        selects
    }

    /// Selects from the row `from` to the one `pointer` rows below the top of the view, kept to
    /// the rows in view, as the pointer can be well past them.
    pub fn drag(&mut self, from: usize, pointer: isize, page: usize) {
        let in_view = pointer.clamp(0, isize::try_from(page).unwrap_or(isize::MAX) - 1);
        let visible = self.visible_rows(page);
        let row = self
            .row_at(in_view.unsigned_abs(), page)
            .map(|row| row.max(visible.start))
            .or(visible.last());
        if let Some(row) = row.filter(|_| self.selection.is_some()) {
            self.selection = Some(selection::drag(from, row));
        }
    }

    /// Waits to jump to the file that a diffstat `entry` names, and reads on for it unless the
    /// rendering is read already.
    pub fn jump_once_read(&mut self, entry: &str) -> Option<Effect> {
        self.jump_to = Some(entry.to_owned());
        let is_read = self.shown.as_ref().is_some_and(|shown| shown.done);
        (!is_read).then(|| self.read_all())
    }

    /// Scrolls to the file to jump to, if there is one, or gives the entry that names none.
    pub fn finish_jump(&mut self) -> Result<(), String> {
        let Some(shown) = &self.shown else {
            self.jump_to = None;
            return Ok(());
        };
        let Some(entry) = self.jump_to.take() else {
            return Ok(());
        };
        let lines = shown.diff_lines();
        let mut seen = HashSet::new();
        let (paths, rows): (Vec<&str>, Vec<usize>) = lines
            .iter()
            .enumerate()
            .flat_map(|(row, lines)| lines.iter().map(move |line| (line.path.as_str(), row)))
            .filter(|(path, _)| seen.insert(*path))
            .unzip();
        let named = diffstat::file_named(&entry, &paths);
        let Some(&row) = named.and_then(|index| rows.get(index)) else {
            return Err(entry);
        };
        self.scroll_to(row);
        Ok(())
    }

    pub fn place(&self) -> Place {
        Place {
            offset: self.offset,
            selection: self.selection,
            swaps: self.swaps,
        }
    }

    /// Goes back to `place`, unless another rendering has replaced the one it is in.
    pub fn go_back(&mut self, place: Place) {
        if place.swaps == self.swaps {
            self.offset = place.offset;
            self.selection = place.selection;
        }
    }

    /// Puts the start of `row` at the top of the view, or as near as the rendering allows.
    fn scroll_to(&mut self, row: usize) {
        self.left = 0;
        self.offset = self.shown.as_ref().map_or(0, |shown| shown.top(row));
        self.clamp_offset();
    }

    fn clamp_offset(&mut self) {
        let height = self.shown.as_ref().map_or(0, Rendering::height);
        self.offset = self.offset.min(height.saturating_sub(1));
    }
}

#[cfg(test)]
impl DiffPane {
    pub fn set_offset(&mut self, offset: usize) {
        self.offset = offset;
    }

    pub fn set_left(&mut self, left: usize) {
        self.left = left;
    }

    pub fn shown_mut(&mut self) -> Option<&mut Rendering> {
        self.shown.as_mut()
    }

    /// As if another rendering had replaced the one shown.
    pub fn swap(&mut self) {
        self.swaps += 1;
    }
}

impl Pending {
    /// `shown` is the rendering of the same diff on screen, if there is one to keep the place of,
    /// and `top` the row and its line to show at the top when none of its lines are found.
    fn progress(&mut self, page: usize, shown: Option<Shown>, top: (usize, usize)) -> Progress {
        let rendering = &self.rendering;
        let (row, line) = top;
        let offset = rendering.top(row)
            + line.min(
                rendering
                    .diff
                    .rows()
                    .get(row)
                    .map_or(0, |row| row.height() - 1),
            );
        if rendering.done {
            return match shown.and_then(|shown| shown.find_in(rendering)) {
                Some(Restored {
                    offset, selection, ..
                }) => Progress::Show { offset, selection },
                None => Progress::Show {
                    offset,
                    selection: None,
                },
            };
        }
        let height = rendering.height();
        if height < self.shown_from {
            return Progress::Wait;
        }
        let found = match shown {
            None => (row < rendering.diff.rows().len()).then_some((offset, offset, None)),
            // Looked for only as each batch asked for arrives, so that a long diff isn't searched
            // once per update.
            Some(_) if height < self.rendering.rows_wanted => None,
            Some(shown) => shown.find_in(rendering).map(|found| {
                let lowest = found.offset.max(rendering.top(found.row));
                (found.offset, lowest, found.selection)
            }),
        };
        match found {
            // Wait for a screenful below the line as well, rather than show it stranded at
            // the bottom of a half-filled view.
            Some((offset, lowest, selection)) if height >= lowest + page => {
                Progress::Show { offset, selection }
            }
            _ if height < self.rendering.rows_wanted => Progress::Wait,
            found => {
                let rows_wanted = found.map_or(2 * height, |(_, lowest, _)| lowest + page);
                self.rendering.rows_wanted = rows_wanted;
                Progress::Read(rows_wanted)
            }
        }
    }
}

fn apply(rendering: &mut Rendering, update: Update) {
    rendering.ends.truncate(update.from);
    let mut end = rendering.height();
    rendering.ends.extend(update.rows.iter().map(|row| {
        end += row.height();
        end
    }));
    rendering.diff.read(update.from, update.rows);
    rendering.images.extend(update.images);
    rendering.select_rows = OnceCell::new();
    rendering.has_entities = OnceCell::new();
    rendering.headed_rows = OnceCell::new();
    rendering.done = update.done;
    // Another, such as a long log, would be searched to its end for one on every update.
    if rendering.diff.request.opens_with_stat() {
        diffstat::link_entries(rendering.diff.rows_mut());
    }
}

//! Where everything goes on the screen, by its size alone.

use std::ops::Range;

use poorgit_config::{EnlargedSideViewLocation, MainPanelSplitMode, ScreenMode};
use ratatui::layout::{Constraint, Direction, Margin, Rect};
use ratatui::widgets::Block;

/// lazygit's thresholds for squashing the side panels, at its default five.
const MIN_HEIGHT_FOR_NORMAL_LAYOUT: u16 = 28;
const MIN_HEIGHT_FOR_TALL_SQUASHED_PANELS: u16 = 21;
/// The rows a panel that needs more keeps while the focused one takes what it needs.
const MIN_HEIGHT_BESIDE_FOCUSED: u16 = 5;
/// lazygit shares the width out in 120ths, so its default `gui.sidePanelWidth` of 0.3333 gives
/// the side panels 40 of them.
const WIDTH_WEIGHTS: f64 = 120.0;

/// The side panels, top to bottom, as `1`–`5` jump to them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Panel {
    Status,
    Files,
    Branches,
    Commits,
    Stash,
}

impl Panel {
    pub const ALL: [Panel; 5] = [
        Panel::Status,
        Panel::Files,
        Panel::Branches,
        Panel::Commits,
        Panel::Stash,
    ];

    pub fn title(self) -> &'static str {
        match self {
            Panel::Status => "Status",
            Panel::Files => "Files",
            Panel::Branches => "Local branches",
            Panel::Commits => "Commits",
            Panel::Stash => "Stash",
        }
    }

    pub fn index(self) -> usize {
        Panel::ALL
            .iter()
            .position(|&panel| panel == self)
            .unwrap_or_default()
    }
}

pub struct Areas {
    pub side: [Rect; 5],
    pub main: Rect,
    /// The command log's window, under the diff panes, while it shows.
    pub extras: Option<Rect>,
    pub footer: Rect,
}

impl Areas {
    pub fn panel(&self, panel: Panel) -> Rect {
        self.side.get(panel.index()).copied().unwrap_or_default()
    }
}

/// What the side panels' heights depend on.
pub struct SidePanels {
    pub focused: Panel,
    /// Set while a panel shows what was opened in it.
    pub fitted: Option<Fitted>,
}

impl SidePanels {
    fn opened_in(&self, panel: Panel) -> bool {
        (self.fitted.as_ref()).is_some_and(|fitted| fitted.opened.get(panel.index()) == Some(&true))
    }
}

/// How the side panels make room for what was opened in some of them.
pub struct Fitted {
    /// Those it was opened in, by `Panel::index`, the first of which takes the rows left over if
    /// none has a use for them.
    pub opened: [bool; 5],
    /// The most rows each has a use for, by `Panel::index`, where that limits it.
    pub needed: [Option<u16>; 5],
}

/// lazygit's default window arrangement: side panels on the left, the main pane on the right,
/// and the options bar along the bottom. Diff panes `side_by_side` take the side panels' room.
/// Out of the normal `screen_mode`, the focused side panel shows alone, and the side panels make
/// way for the main window while it is `main_window_focused`, as lazygit's
/// `getMidSectionWeights`. A focused command log counts, unlike lazygit's extras window, which
/// the full mode would hide while it has focus.
pub fn areas(
    area: Rect,
    side_panels: &SidePanels,
    main_window_focused: bool,
    screen_mode: ScreenMode,
    gui: &poorgit_config::Gui,
    side_by_side: bool,
    extras_height: Option<u16>,
) -> Areas {
    let side_panel_width = gui.side_panel_width.clamp(0.0, 1.0);
    // Clamped to 0–1, both weights fit a u16.
    let side_weight = (WIDTH_WEIGHTS * side_panel_width).round() as u16;
    let main_weight = if side_by_side {
        side_weight.saturating_mul(5)
    } else {
        (WIDTH_WEIGHTS * (1.0 - side_panel_width)).round() as u16
    };
    let top = gui.enlarged_side_view_location == EnlargedSideViewLocation::Top;
    let (side_weight, main_weight) = match screen_mode {
        ScreenMode::Normal => (side_weight, main_weight),
        _ if main_window_focused => (0, main_weight),
        ScreenMode::Half if top => (side_weight, side_weight.saturating_mul(2)),
        ScreenMode::Half => (side_weight, side_weight),
        ScreenMode::Full => (side_weight, 0),
    };
    let [body, footer] = split(area, Direction::Vertical, [Size::Weight(1), Size::Fixed(1)]);
    let direction = if screen_mode == ScreenMode::Half && top {
        Direction::Vertical
    } else {
        Direction::Horizontal
    };
    let [side, main] = split(
        body,
        direction,
        [Size::Weight(side_weight), Size::Weight(main_weight)],
    );
    let expanded = gui
        .expand_focused_side_panel
        .then_some(gui.expanded_side_panel_weight);
    let focused = side_panels.focused;
    let sizes = match screen_mode {
        ScreenMode::Normal => {
            let sizes =
                Panel::ALL.map(|panel| side_size(panel, side_panels, expanded, side.height));
            match &side_panels.fitted {
                Some(fitted) => fit(sizes, focused, fitted, side),
                None => sizes,
            }
        }
        _ => Panel::ALL.map(|panel| Size::Weight((panel == focused).into())),
    };
    let (main, extras) = match extras_height {
        Some(height) if !main.is_empty() => {
            let [main, extras] = split(
                main,
                Direction::Vertical,
                [Size::Weight(1), Size::Fixed(height)],
            );
            (main, Some(extras))
        }
        _ => (main, None),
    };
    Areas {
        side: split(side, Direction::Vertical, sizes),
        main,
        extras,
        footer,
    }
}

/// `panel`'s height in lazygit's side panel arrangement, the focused one weighing `expanded`
/// where it is set, as `gui.expandFocusedSidePanel` has it. The files of a stash entry have a share
/// of the room without focus too.
fn side_size(panel: Panel, side_panels: &SidePanels, expanded: Option<u16>, height: u16) -> Size {
    let focused = side_panels.focused;
    if height >= MIN_HEIGHT_FOR_NORMAL_LAYOUT {
        return match panel {
            Panel::Status => Size::Fixed(3),
            Panel::Stash if panel != focused && !side_panels.opened_in(panel) => Size::Fixed(3),
            _ if panel == focused => Size::Weight(expanded.unwrap_or(1)),
            _ => Size::Weight(1),
        };
    }
    if panel == focused {
        Size::Weight(1)
    } else if height >= MIN_HEIGHT_FOR_TALL_SQUASHED_PANELS {
        Size::Fixed(3)
    } else {
        Size::Fixed(1)
    }
}

/// `sizes`, with no panel in `side` taller than it needs to be, and the `focused` one as tall as
/// that if the others leave room.
fn fit(mut sizes: [Size; 5], focused: Panel, fitted: &Fitted, side: Rect) -> [Size; 5] {
    let kept_by_others: u16 = (Panel::ALL.into_iter().zip(sizes).zip(fitted.needed))
        .filter(|((panel, _), _)| *panel != focused)
        .map(|((_, size), needed)| {
            let kept = match size {
                Size::Fixed(height) => height,
                Size::Weight(_) => MIN_HEIGHT_BESIDE_FOCUSED,
            };
            needed.map_or(kept, |needed| needed.min(kept))
        })
        .sum();
    if let Some(size) = sizes.get_mut(focused.index())
        && let Some(Some(needed)) = fitted.needed.get(focused.index())
    {
        *size = Size::Fixed(side.height.saturating_sub(kept_by_others).min(*needed));
    }
    // What one leaves goes to the others, which can then be taller than they need.
    loop {
        let shares = split(side, Direction::Vertical, sizes);
        let before = sizes;
        for ((size, share), needed) in sizes.iter_mut().zip(shares).zip(fitted.needed) {
            if let Some(needed) = needed.filter(|&needed| needed < share.height) {
                *size = Size::Fixed(needed);
            }
        }
        if sizes == before {
            break;
        }
    }
    let is_filled = sizes.iter().any(|size| matches!(size, Size::Weight(_)));
    let first_opened = (sizes.iter_mut().zip(fitted.opened)).find(|(_, is_opened)| *is_opened);
    if !is_filled && let Some((size, _)) = first_opened {
        *size = Size::Weight(1);
    }
    sizes
}

/// A window's size in lazygit's boxlayout: fixed, or a weight of the room the fixed ones leave.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Size {
    Fixed(u16),
    Weight(u16),
}

/// `area` cut along `direction` into `boxes`, as boxlayout's `ArrangeWindows` does.
pub fn split<const N: usize>(area: Rect, direction: Direction, boxes: [Size; N]) -> [Rect; N] {
    let space = match direction {
        Direction::Horizontal => area.width,
        Direction::Vertical => area.height,
    };
    let mut offset = 0u16;
    box_sizes(boxes, space).map(|size| {
        let rect = match direction {
            Direction::Horizontal => {
                Rect::new(area.x.saturating_add(offset), area.y, size, area.height)
            }
            Direction::Vertical => {
                Rect::new(area.x, area.y.saturating_add(offset), area.width, size)
            }
        };
        offset = offset.saturating_add(size);
        // Fixed sizes can add up to more than there is room for.
        rect.intersection(area)
    })
}

/// boxlayout's `calcSizes`: fixed boxes take their size, as far as there is room, and weighted
/// ones share what is left by their weights in lowest terms, the remainder handed out a cell at
/// a time from the first, each taking at most its weight, rather than rounded.
fn box_sizes<const N: usize>(boxes: [Size; N], space: u16) -> [u16; N] {
    fn gcd(a: u32, b: u32) -> u32 {
        if b == 0 { a } else { gcd(b, a % b) }
    }
    let weight = |size: Size| match size {
        Size::Weight(weight) => u32::from(weight),
        Size::Fixed(_) => 0,
    };
    let divisor = boxes
        .iter()
        .map(|&size| weight(size))
        .filter(|&weight| weight > 0)
        .reduce(gcd)
        .unwrap_or(1);
    let mut weights = boxes.map(|size| weight(size) / divisor);
    let reserved: u32 = boxes
        .iter()
        .map(|size| match size {
            Size::Fixed(fixed) => u32::from(*fixed),
            Size::Weight(_) => 0,
        })
        .sum();
    let total: u32 = weights.iter().sum();
    let room = u32::from(space).saturating_sub(reserved);
    let unit = room.checked_div(total).unwrap_or(0);
    let mut extra = room.checked_rem(total).unwrap_or(0);
    let mut sizes = boxes.map(|size| match size {
        Size::Fixed(fixed) => u32::from(fixed.min(space)),
        Size::Weight(_) => 0,
    });
    for (size, weight) in sizes.iter_mut().zip(&weights) {
        if *weight > 0 {
            *size = unit * weight;
        }
    }
    // The remainder is less than the weights' total, so this hands it all out.
    while extra > 0 {
        for (size, weight) in sizes.iter_mut().zip(weights.iter_mut()) {
            if *weight > 0 && extra > 0 {
                *size += 1;
                *weight -= 1;
                extra -= 1;
            }
        }
    }
    sizes.map(|size| u16::try_from(size).unwrap_or(u16::MAX))
}

/// The area inside a panel's border.
pub fn inner(area: Rect) -> Rect {
    Block::bordered().inner(area)
}

/// Whether the unstaged and staged panes go side by side on a screen of `width` by `height`, as
/// lazygit's `splitMainPanelSideBySide` decides.
pub fn puts_panes_side_by_side(mode: MainPanelSplitMode, width: u16, height: u16) -> bool {
    match mode {
        MainPanelSplitMode::Vertical => false,
        MainPanelSplitMode::Horizontal => true,
        // Room for two 80-column panes beside 40 columns of side panels, or too short to
        // stack them.
        MainPanelSplitMode::Flexible => width >= 200 || height <= 30,
    }
}

/// `section` cut into the unstaged and staged panes, one above the other by their `weights`. The
/// staged one takes no more than the `fitted` height of its diff, where that is known.
pub fn stacked_panes(section: Rect, weights: [u16; 2], fitted: Option<u16>) -> [Rect; 2] {
    let [main, secondary] = weights.map(Size::Weight);
    let [_, share] = split(section, Direction::Vertical, [main, secondary]);
    let secondary = fitted
        .filter(|&fitted| fitted < share.height)
        .map_or(secondary, Size::Fixed);
    split(section, Direction::Vertical, [main, secondary])
}

/// The columns beside a diff that mark its lines, such as those in the custom patch.
pub const GUTTER_WIDTH: u16 = 2;

/// lazygit's popup width: four sevenths of the screen, at least 80 columns where there are.
pub fn popup_width(area: Rect) -> u16 {
    (area.width * 4 / 7)
        .max(80)
        .min(area.width.saturating_sub(4))
}

/// The columns a popup over `area` has for text, inside its border and margin.
pub fn popup_text_width(area: Rect) -> usize {
    popup_width(area).saturating_sub(4).into()
}

/// The area for text in a popup or pane at `area`, inside its border and margin.
pub fn popup_text_area(area: Rect) -> Rect {
    inner(area).inner(Margin::new(1, 0))
}

/// The rows a popup over `area` has at most, inside its border.
pub fn popup_rows(area: Rect) -> usize {
    area.height.saturating_sub(2).into()
}

/// Where a popup is drawn over `area` to show `rows` rows, or as many as fit.
pub fn popup_of_rows(area: Rect, rows: usize) -> Rect {
    let height = u16::try_from(rows)
        .unwrap_or(u16::MAX)
        .saturating_add(2)
        .min(area.height);
    area.centered(
        Constraint::Length(popup_width(area)),
        Constraint::Length(height),
    )
}

/// `popup` moved below or above `rows` of the screen if it covers any, where `area` has room.
pub fn clear_of(popup: Rect, rows: &Range<u16>, area: Rect) -> Rect {
    let y = if popup.bottom() <= rows.start || rows.end <= popup.y {
        popup.y
    } else if rows.end + popup.height <= area.bottom() {
        rows.end
    } else if area.y + popup.height <= rows.start {
        rows.start - popup.height
    } else {
        popup.y
    };
    Rect { y, ..popup }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shares_out_space_as_boxlayout_does() {
        use Size::{Fixed, Weight};
        // In lowest terms, 1:5 of 80 is 13 and 65, and the 2 left over go one to each.
        assert_eq!(box_sizes([Weight(40), Weight(200)], 80), [14, 66]);
        assert_eq!(box_sizes([Weight(40), Weight(80)], 160), [54, 106]);
        assert_eq!(
            box_sizes([Fixed(3), Weight(1), Weight(1), Weight(1), Fixed(3)], 34),
            [3, 10, 9, 9, 3]
        );
        // A weight takes at most as many of the cells left over as it weighs.
        assert_eq!(box_sizes([Weight(1), Weight(3)], 7), [2, 5]);
        assert_eq!(box_sizes([Fixed(10), Weight(1)], 4), [4, 0]);
    }

    #[test]
    fn moves_a_popup_off_the_selected_rows() {
        let area = Rect::new(0, 0, 100, 30);
        let popup = Rect::new(10, 13, 80, 4);
        for (rows, y) in [
            (5..13, 13),
            (17..20, 13),
            (12..14, 14),
            (16..26, 26),
            (16..27, 12),
            (3..28, 13),
        ] {
            let moved = clear_of(popup, &rows, area);
            assert_eq!(moved, Rect { y, ..popup }, "{rows:?}");
        }
    }
}

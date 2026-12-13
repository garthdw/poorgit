//! Scrolling a view while something is dragged at its edge, as the lazygit fork's
//! `DragAutoscroller`: once the pointer has stayed in a zone along the edge for a moment, the view
//! scrolls a row at a time, faster the nearer the edge, until the pointer leaves the zone.

use std::time::Duration;

/// How long the pointer stays in a zone before scrolling starts, so that passing through doesn't.
const INITIAL_DELAY: Duration = Duration::from_millis(300);
const SLOW: Duration = Duration::from_millis(250);
const FAST: Duration = Duration::from_millis(100);
const VERY_FAST: Duration = Duration::from_millis(50);

/// A scroll step to take after `after`, if it is still the current one by then.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Tick {
    pub generation: u64,
    pub after: Duration,
}

#[derive(Debug, Default)]
pub struct Autoscroll {
    /// Changed whenever the direction changes or scrolling stops, so that a tick scheduled
    /// before then is told apart.
    generation: u64,
    /// Up the view if negative, down it if positive, or not at all.
    direction: isize,
    interval: Duration,
    /// The pointer's row from the viewport's top, outside it when negative or past its height.
    pointer: isize,
}

impl Autoscroll {
    /// Follows the pointer at `pointer` rows from the top of a viewport `height` rows tall,
    /// giving the first tick to schedule when the pointer has entered a zone that scrolls.
    /// `can_scroll` says whether there is anything to scroll to in a direction.
    pub fn update(
        &mut self,
        pointer: isize,
        height: usize,
        can_scroll: impl Fn(isize) -> bool,
    ) -> Option<Tick> {
        let (direction, interval) = match zone(pointer, height) {
            (direction, _) if direction != 0 && !can_scroll(direction) => (0, Duration::ZERO),
            zone => zone,
        };
        self.pointer = pointer;
        self.interval = interval;
        if direction == self.direction {
            return None;
        }
        self.generation += 1;
        self.direction = direction;
        (direction != 0).then_some(Tick {
            generation: self.generation,
            after: INITIAL_DELAY,
        })
    }

    pub fn cancel(&mut self) {
        self.generation += 1;
        self.direction = 0;
    }

    /// The direction to scroll for tick `generation`, unless it has been overtaken.
    pub fn direction(&self, generation: u64) -> Option<isize> {
        (generation == self.generation && self.direction != 0).then_some(self.direction)
    }

    /// The tick after this one.
    pub fn next(&self) -> Tick {
        Tick {
            generation: self.generation,
            after: self.interval,
        }
    }

    pub fn pointer(&self) -> isize {
        self.pointer
    }
}

/// lazygit's `dragAutoscrollZone`: past the viewport scrolls very fast, its outermost row fast,
/// the row inside that slowly, and anywhere further in not at all.
fn zone(pointer: isize, height: usize) -> (isize, Duration) {
    let last = isize::try_from(height).unwrap_or(isize::MAX) - 1;
    match pointer {
        _ if pointer < 0 => (-1, VERY_FAST),
        0 => (-1, FAST),
        1 => (-1, SLOW),
        _ if pointer > last => (1, VERY_FAST),
        _ if pointer == last => (1, FAST),
        _ if pointer == last - 1 => (1, SLOW),
        _ => (0, Duration::ZERO),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    #[test]
    fn scrolls_faster_the_nearer_the_edge() {
        let zones: Vec<(isize, Duration)> = (-1..=10).map(|pointer| zone(pointer, 10)).collect();
        assert_eq!(
            zones,
            [
                (-1, VERY_FAST),
                (-1, FAST),
                (-1, SLOW),
                (0, Duration::ZERO),
                (0, Duration::ZERO),
                (0, Duration::ZERO),
                (0, Duration::ZERO),
                (0, Duration::ZERO),
                (0, Duration::ZERO),
                (1, SLOW),
                (1, FAST),
                (1, VERY_FAST),
            ]
        );
    }

    #[test]
    fn starts_after_a_delay_and_stops_once_overtaken() {
        let mut autoscroll = Autoscroll::default();
        assert_eq!(autoscroll.update(5, 10, |_| true), None);
        let tick = autoscroll.update(10, 10, |_| true);
        assert_eq!(
            tick,
            Some(Tick {
                generation: 1,
                after: INITIAL_DELAY
            })
        );
        assert_eq!(autoscroll.direction(1), Some(1));
        assert_eq!(autoscroll.next().after, VERY_FAST);
        assert_eq!(
            autoscroll.update(9, 10, |_| true),
            None,
            "the same way, only slower"
        );
        assert_eq!(autoscroll.next().after, FAST);
        assert_eq!(
            autoscroll.update(-1, 10, |_| false),
            None,
            "nothing up there"
        );
        assert_eq!(autoscroll.direction(1), None, "the scheduled tick is stale");
    }
}

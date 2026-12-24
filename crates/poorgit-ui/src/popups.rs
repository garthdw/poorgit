//! The popup in use, what waits for it to close, and the questions they ask.

use std::collections::VecDeque;

use poorgit_git::Head;

use crate::app::Effect;
use crate::popup::Popup;

#[derive(Debug, Default)]
pub struct Popups {
    shown: Option<Asking<Popup>>,
    /// Those that the popup in use was opened over, the last of which comes back once it closes.
    beneath: Vec<Asking<Popup>>,
    /// What opens once the popup in use is closed.
    waiting: VecDeque<Asking<Waiting>>,
    /// The question of the event being handled, until a popup is to ask it.
    unasked: Option<u64>,
    /// The questions to answer, which hold the changes waiting until then.
    unanswered: Vec<u64>,
    /// How many have opened unexpectedly, as a key meant for what was there before isn't an answer
    /// to one.
    opened: u64,
    /// The last of them to have been shown long enough to read.
    read: u64,
}

/// A popup, or what opens one, and the number of the question it asks, if it asks one.
#[derive(Debug)]
struct Asking<T> {
    popup: T,
    question: Option<u64>,
}

impl<T: PartialEq> Asking<T> {
    /// Has it ask `question` too, if it is the same as `popup`.
    fn asks_for(&mut self, popup: &T, question: Option<u64>) -> bool {
        let is_same = self.popup == *popup;
        if is_same {
            self.question = question.or(self.question);
        }
        is_same
    }
}

/// What opens once the popup in use is closed.
#[derive(Debug, PartialEq, Eq)]
pub enum Waiting {
    Popup(Box<Popup>),
    /// Asks before losing something, if `head` is still what is checked out.
    Losing {
        popup: Box<Popup>,
        head: Option<Head>,
    },
    /// Works a menu out again, as what it offers may have changed while it waited.
    Plan(Box<Effect>),
}

impl Popups {
    pub fn shown(&self) -> Option<&Popup> {
        Some(&self.shown.as_ref()?.popup)
    }

    pub fn shown_mut(&mut self) -> Option<&mut Popup> {
        Some(&mut self.shown.as_mut()?.popup)
    }

    /// The question that the popup in use asks.
    pub fn question(&self) -> Option<u64> {
        self.shown.as_ref()?.question
    }

    /// Shows `popup`, in place of any in use, to ask the question of the event being handled, if
    /// it has one.
    pub fn show(&mut self, popup: Popup) {
        let question = self.unasked.take();
        self.show_asking(popup, question);
    }

    /// Shows `popup`, in place of any in use, to ask `question`.
    pub fn show_asking(&mut self, popup: Popup, question: Option<u64>) {
        self.shown = Some(Asking { popup, question });
    }

    /// Shows `popup` over the one in use, which comes back once it closes.
    pub fn show_over(&mut self, popup: Popup) {
        self.beneath.extend(self.shown.take());
        self.show_asking(popup, None);
    }

    pub fn close(&mut self) -> Option<Popup> {
        let closed = std::mem::replace(&mut self.shown, self.beneath.pop());
        Some(closed?.popup)
    }

    /// Closes the popup in use, and forgets any that waits for it to close, if it is `outdated`.
    pub fn close_if(&mut self, outdated: impl Fn(&Popup) -> bool) {
        if self.shown().is_some_and(&outdated) {
            self.close();
        }
        self.forget_waiting(outdated);
    }

    /// Forgets the popups that wait for the one in use to close and are `outdated`.
    pub fn forget_waiting(&mut self, outdated: impl Fn(&Popup) -> bool) {
        self.waiting
            .retain(|it| !matches!(&it.popup, Waiting::Popup(popup) if outdated(popup)));
    }

    /// Opens `waiting` once the popup in use is closed, and once however often it was asked for.
    pub fn wait(&mut self, waiting: Waiting) {
        let question = self.unasked.take();
        let is_open = match (&waiting, &mut self.shown) {
            (Waiting::Popup(popup), Some(shown)) => shown.asks_for(popup, question),
            _ => false,
        };
        if !is_open && !(self.waiting.iter_mut()).any(|it| it.asks_for(&waiting, question)) {
            self.waiting.push_back(Asking {
                popup: waiting,
                question,
            });
        }
    }

    /// Opens `popup` before anything else that waits.
    pub fn wait_first(&mut self, popup: Popup) {
        self.waiting.push_front(Asking {
            popup: Waiting::Popup(Box::new(popup)),
            question: self.unasked.take(),
        });
    }

    /// Takes the first of what waits, with the question it asks.
    pub fn next_waiting(&mut self) -> Option<(Waiting, Option<u64>)> {
        let Asking { popup, question } = self.waiting.pop_front()?;
        Some((popup, question))
    }

    /// Has the next popup ask `question`, which has to be answered.
    pub fn ask(&mut self, question: u64) {
        self.unasked = Some(question);
        self.unanswered.push(question);
    }

    /// The question of the event being handled, for a popup to ask it, if none has yet.
    pub fn take_unasked(&mut self) -> Option<u64> {
        self.unasked.take()
    }

    /// Takes the questions that nothing asks any more.
    pub fn take_closed(&mut self) -> Vec<u64> {
        self.unasked = None;
        let open = self.shown.iter().chain(&self.beneath);
        let asked: Vec<u64> = open
            .map(|it| it.question)
            .chain(self.waiting.iter().map(|it| it.question))
            .flatten()
            .collect();
        self.unanswered
            .extract_if(.., |question| !asked.contains(question))
            .collect()
    }

    /// Holds keys back from the popup in use until it has been read, giving the number to call
    /// `read` with then.
    pub fn give_time_to_read(&mut self) -> u64 {
        self.opened += 1;
        self.opened
    }

    pub fn read(&mut self, opened: u64) {
        self.read = self.read.max(opened);
    }

    /// Stops holding keys back.
    pub fn read_all(&mut self) {
        self.read = self.opened;
    }

    /// Whether the popup in use has been shown long enough to read, so that it takes keys.
    pub fn is_read(&self) -> bool {
        self.read == self.opened
    }
}

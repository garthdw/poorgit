//! What lazygit shows at the bottom left, before the options: what is under way, with a
//! spinner, and toasts that pass after a few seconds. What is under way on items of a list shows
//! on them instead, as lazygit's inline statuses.

use std::borrow::Cow;
use std::path::PathBuf;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Status {
    pub id: u64,
    pub message: String,
    pub kind: Kind,
    /// The items a waiting status is about, which tell it from others with its message.
    items: Vec<Item>,
    /// Whether it shows on its items in place of the footer.
    inline: bool,
    /// Whether it waits for others before it.
    queued: bool,
}

/// An item of a list that a waiting status can show on, as lazygit's `HasUrn`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Item {
    Branch(String),
    Remote(String),
    /// A remote branch by its short name, such as `origin/main`.
    RemoteBranch(String),
    Tag(String),
    Worktree(PathBuf),
}

impl Item {
    pub fn remote_branch(remote: &str, branch: &str) -> Self {
        Self::RemoteBranch(format!("{remote}/{branch}"))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// Under way until it is stopped.
    Waiting,
    Toast,
    /// A toast about something that is now complete.
    SuccessToast,
    /// A toast about something that couldn't be done.
    ErrorToast,
}

/// What shows on an item whose change waits for those before it.
pub const QUEUED: &str = "Queued";

/// How long changes wait before poorgit says so, as most start sooner than it could be read.
const QUEUED_DELAY: Duration = Duration::from_millis(300);

#[derive(Debug, Default)]
pub struct Statuses {
    list: Vec<Status>,
    next_id: u64,
    /// The changes that wait for those before them, the next first.
    queued: Vec<String>,
    /// When changes last began to wait.
    queued_at: Option<Instant>,
}

impl Statuses {
    /// Shows `message` until `stop` is called with it.
    pub fn start(&mut self, message: &str) {
        self.start_on(message, Vec::new(), false);
    }

    /// Shows `message` about `items`, on them if `inline`, else in the footer, until `stop_on`
    /// is called with both or `expire` with the id it returns.
    pub fn start_on(&mut self, message: &str, items: Vec<Item>, inline: bool) -> u64 {
        self.add(message.to_owned(), Kind::Waiting, items, inline)
    }

    /// Stops the oldest status under way with `message`, whatever it is about.
    pub fn stop(&mut self, message: &str) {
        self.stop_where(|status| status.message == message);
    }

    pub fn stop_on(&mut self, message: &str, items: &[Item]) {
        self.stop_where(|status| status.message == message && status.items == items);
    }

    fn stop_where(&mut self, matches: impl Fn(&Status) -> bool) {
        if let Some(index) = self
            .list
            .iter()
            .position(|status| status.kind == Kind::Waiting && matches(status))
        {
            self.list.remove(index);
        }
    }

    /// Shows `message` as a toast of `kind`, returning its id and how long until it is to go:
    /// two seconds, or four for an error, as lazygit has it.
    pub fn toast(&mut self, message: String, kind: Kind) -> (u64, Duration) {
        let id = self.add(message, kind, Vec::new(), false);
        let shown_for = if kind == Kind::ErrorToast { 4 } else { 2 };
        (id, Duration::from_secs(shown_for))
    }

    pub fn expire(&mut self, id: u64) {
        self.list.retain(|status| status.id != id);
    }

    /// What shows in the footer at `now`: the newest. lazygit shows the oldest of its queue, which
    /// leaves the first of a quick run of toasts, such as cycling through renderers, naming the
    /// wrong one. What is queued shows over what is under way, which may be one of those queued,
    /// but not over a toast, which soon passes.
    pub fn shown(&self, now: Instant) -> Option<(Cow<'_, str>, Kind)> {
        let newest = self.list.iter().rev().find(|status| !status.inline);
        let toast = newest.filter(|status| status.kind != Kind::Waiting);
        if toast.is_none()
            && let Some(queued) = self.queued(now)
        {
            return Some((queued.into(), Kind::Waiting));
        }
        newest.map(|status| (status.message.as_str().into(), status.kind))
    }

    /// Takes in which changes `wait` for those before them, the next first.
    pub fn queue(&mut self, waiting: Vec<String>) {
        if waiting.is_empty() {
            self.queued_at = None;
        } else {
            self.queued_at.get_or_insert_with(Instant::now);
        }
        self.queued = waiting;
        for status in &mut self.list {
            status.queued = false;
        }
    }

    /// The changes that `queue` was last given.
    pub fn queued_changes(&self) -> &[String] {
        &self.queued
    }

    /// Marks the status with `id` as queued, until the next `queue`.
    pub fn mark_queued(&mut self, id: u64) {
        if let Some(status) = self.list.iter_mut().find(|status| status.id == id) {
            status.queued = true;
        }
    }

    /// Marks the newest status with `message` about `items` as queued, until the next `queue`.
    pub fn mark_queued_on(&mut self, message: &str, items: &[Item]) {
        let newest = (self.list.iter_mut().rev())
            .find(|status| !status.queued && status.message == message && status.items == items);
        if let Some(status) = newest {
            status.queued = true;
        }
    }

    /// Whether changes have waited long enough by `now` to say so.
    fn has_waited(&self, now: Instant) -> bool {
        self.queued_at
            .is_some_and(|since| now.saturating_duration_since(since) >= QUEUED_DELAY)
    }

    /// What to say has waited by `now`, if anything.
    fn queued(&self, now: Instant) -> Option<String> {
        if !self.has_waited(now) {
            return None;
        }
        let (next, more) = self.queued.split_first()?;
        Some(match more.len() {
            0 => format!("Queued: {next}"),
            more => format!("Queued: {next} and {more} more"),
        })
    }

    /// What is under way or queued, shown on `item`.
    #[cfg(test)]
    pub fn on(&self, item: &Item) -> Option<&str> {
        self.list
            .iter()
            .find(|status| status.inline && status.items.contains(item))
            .map(|status| status.message.as_str())
    }

    /// What to show on `item` at `now`: what is under way, or `QUEUED` if it all waits.
    pub fn shown_on(&self, item: &Item, now: Instant) -> Option<&str> {
        let mut on_item =
            (self.list.iter()).filter(|status| status.inline && status.items.contains(item));
        let first = on_item.clone().next()?;
        Some(match on_item.find(|status| !status.queued) {
            Some(running) => &running.message,
            None if self.has_waited(now) => QUEUED,
            None => &first.message,
        })
    }

    /// Whether something is under way, for the spinner to turn.
    pub fn waiting(&self) -> bool {
        !self.queued.is_empty() || self.list.iter().any(|status| status.kind == Kind::Waiting)
    }

    fn add(&mut self, message: String, kind: Kind, items: Vec<Item>, inline: bool) -> u64 {
        self.next_id += 1;
        let id = self.next_id;
        self.list.push(Status {
            id,
            message,
            kind,
            items,
            inline,
            queued: false,
        });
        id
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    fn shown(statuses: &Statuses) -> Option<Cow<'_, str>> {
        shown_at(statuses, Instant::now())
    }

    fn shown_at(statuses: &Statuses, now: Instant) -> Option<Cow<'_, str>> {
        statuses.shown(now).map(|(message, _)| message)
    }

    #[test]
    fn shows_the_newest_until_it_stops_or_expires() {
        let mut statuses = Statuses::default();
        statuses.start("Pushing");
        let (toast, after) = statuses.toast("Diff renderer: delta".into(), Kind::Toast);
        assert_eq!(after, Duration::from_secs(2));
        assert_eq!(shown(&statuses).as_deref(), Some("Diff renderer: delta"));
        statuses.expire(toast);
        assert_eq!(shown(&statuses).as_deref(), Some("Pushing"));
        assert!(statuses.waiting());
        statuses.stop("Pushing");
        assert_eq!(shown(&statuses), None);
        assert!(!statuses.waiting());
        let (_, after) = statuses.toast("No file".into(), Kind::ErrorToast);
        assert_eq!(after, Duration::from_secs(4));
    }

    #[test]
    fn says_what_is_queued_once_it_has_waited() {
        let mut statuses = Statuses::default();
        let later = |statuses: &Statuses| {
            shown_at(statuses, Instant::now() + QUEUED_DELAY).map(Cow::into_owned)
        };
        statuses.queue(vec!["Push main".into()]);
        assert_eq!(shown(&statuses), None, "not at once");
        assert!(statuses.waiting(), "for it to be drawn in a moment");
        assert_eq!(later(&statuses).as_deref(), Some("Queued: Push main"));
        statuses.queue(["Push main", "Commit", "Fetch"].map(String::from).into());
        statuses.start("Committing");
        assert_eq!(
            later(&statuses).as_deref(),
            Some("Queued: Push main and 2 more")
        );
        statuses.toast("Copied".into(), Kind::Toast);
        assert_eq!(later(&statuses).as_deref(), Some("Copied"));

        statuses.queue(Vec::new());
        statuses.stop("Committing");
        assert_eq!(later(&statuses).as_deref(), Some("Copied"));
        assert!(!statuses.waiting());
    }

    #[test]
    fn shows_on_its_items_in_place_of_the_footer() {
        let mut statuses = Statuses::default();
        let main = Item::Branch("main".into());
        statuses.start("Fetching");
        statuses.start_on("Pushing", vec![main.clone()], true);
        assert_eq!(shown(&statuses).as_deref(), Some("Fetching"));
        assert_eq!(statuses.on(&main), Some("Pushing"));
        assert_eq!(statuses.on(&Item::Branch("topic".into())), None);
        statuses.stop("Fetching");
        assert_eq!(shown(&statuses), None);
        assert!(statuses.waiting(), "for the spinner on the branch");
        statuses.stop("Pushing");
        assert_eq!(statuses.on(&main), None);
    }

    #[test]
    fn shows_on_an_item_that_all_about_it_waits() {
        let mut statuses = Statuses::default();
        let main = Item::Branch("main".into());
        let items = || vec![main.clone()];
        let pushing = statuses.start_on("Pushing", items(), true);
        statuses.start_on("Deleting", items(), true);
        statuses.queue(
            ["Push main", "Delete local branch topic"]
                .map(String::from)
                .into(),
        );
        let now = Instant::now();
        let later = now + QUEUED_DELAY;
        statuses.mark_queued_on("Deleting", &items());
        assert_eq!(statuses.shown_on(&main, later), Some("Pushing"));
        statuses.mark_queued(pushing);
        assert_eq!(statuses.shown_on(&main, later), Some(QUEUED));
        assert_eq!(statuses.shown_on(&main, now), Some("Pushing"), "not yet");
        statuses.queue(Vec::new());
        assert_eq!(statuses.shown_on(&main, later), Some("Pushing"));
    }

    #[test]
    fn stops_the_one_about_the_items_it_is_given() {
        let mut statuses = Statuses::default();
        let main = Item::Branch("main".into());
        let v1 = Item::Tag("v1".into());
        statuses.start_on("Deleting", vec![main.clone()], false);
        statuses.start_on("Deleting", vec![v1.clone()], true);
        statuses.stop_on("Deleting", std::slice::from_ref(&v1));
        assert_eq!(statuses.on(&v1), None);
        assert_eq!(
            shown(&statuses).as_deref(),
            Some("Deleting"),
            "main's, in the footer"
        );
        statuses.stop_on("Deleting", &[main]);
        assert!(!statuses.waiting());
    }
}

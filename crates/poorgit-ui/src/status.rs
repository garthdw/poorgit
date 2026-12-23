//! What lazygit shows at the bottom left, before the options: what is under way, with a
//! spinner, and toasts that pass after a few seconds. What is under way on items of a list shows
//! on them instead, as lazygit's inline statuses.

use std::path::PathBuf;
use std::time::Duration;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Status {
    pub id: u64,
    pub message: String,
    pub kind: Kind,
    /// The items a waiting status is about, which tell it from others with its message.
    items: Vec<Item>,
    /// Whether it shows on its items in place of the footer.
    inline: bool,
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

#[derive(Debug, Default)]
pub struct Statuses {
    list: Vec<Status>,
    next_id: u64,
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

    /// The one shown: the newest. lazygit shows the oldest of its queue, which leaves the
    /// first of a quick run of toasts, such as cycling through renderers, naming the wrong one.
    pub fn shown(&self) -> Option<&Status> {
        self.list.iter().rev().find(|status| !status.inline)
    }

    /// What is under way, shown on `item`.
    pub fn on(&self, item: &Item) -> Option<&str> {
        self.list
            .iter()
            .find(|status| status.inline && status.items.contains(item))
            .map(|status| status.message.as_str())
    }

    /// Whether something is under way, for the spinner to turn.
    pub fn waiting(&self) -> bool {
        self.list.iter().any(|status| status.kind == Kind::Waiting)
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
        });
        id
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    fn shown(statuses: &Statuses) -> Option<&str> {
        statuses.shown().map(|status| status.message.as_str())
    }

    #[test]
    fn shows_the_newest_until_it_stops_or_expires() {
        let mut statuses = Statuses::default();
        statuses.start("Pushing");
        let (toast, after) = statuses.toast("Diff renderer: delta".into(), Kind::Toast);
        assert_eq!(after, Duration::from_secs(2));
        assert_eq!(shown(&statuses), Some("Diff renderer: delta"));
        statuses.expire(toast);
        assert_eq!(shown(&statuses), Some("Pushing"));
        assert!(statuses.waiting());
        statuses.stop("Pushing");
        assert_eq!(shown(&statuses), None);
        assert!(!statuses.waiting());
        let (_, after) = statuses.toast("No file".into(), Kind::ErrorToast);
        assert_eq!(after, Duration::from_secs(4));
    }

    #[test]
    fn shows_on_its_items_in_place_of_the_footer() {
        let mut statuses = Statuses::default();
        let main = Item::Branch("main".into());
        statuses.start("Fetching");
        statuses.start_on("Pushing", vec![main.clone()], true);
        assert_eq!(shown(&statuses), Some("Fetching"));
        assert_eq!(statuses.on(&main), Some("Pushing"));
        assert_eq!(statuses.on(&Item::Branch("topic".into())), None);
        statuses.stop("Fetching");
        assert_eq!(shown(&statuses), None);
        assert!(statuses.waiting(), "for the spinner on the branch");
        statuses.stop("Pushing");
        assert_eq!(statuses.on(&main), None);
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
        assert_eq!(shown(&statuses), Some("Deleting"), "main's, in the footer");
        statuses.stop_on("Deleting", &[main]);
        assert!(!statuses.waiting());
    }
}

//! How the files with changes are laid out, and the orders a renderer gives to read them in.

use std::collections::HashMap;

use poorgit_filetree::{FileTree, Layout, Options};
use poorgit_git::File;
use poorgit_git::bstr::BString;

use crate::Command;

/// The commits that files change between, the first being `None` where they are from nothing.
pub type DiffRange = (Option<String>, String);

/// How the files of commits, branches and pull requests are laid out: as last chosen, or else in
/// the order of the renderer that gives one.
#[derive(Debug, Default)]
pub struct CommitLayout {
    chosen: Option<Layout>,
    /// The orders known, or `None` for one that is asked for. The hashes of the commits fix an
    /// order, so it is asked for only once.
    orders: HashMap<DiffRange, Option<Vec<BString>>>,
}

/// What there is to do for an order that is wanted.
#[derive(Debug)]
pub enum WantedOrder {
    Known(Vec<BString>),
    Ask(Box<Command>),
}

impl CommitLayout {
    /// The options for a tree of such files, from the frontend's own. `can_order` is whether a
    /// renderer gives an order.
    pub fn options(&self, options: Options, can_order: bool) -> Options {
        let by_default = if can_order {
            Layout::Ordered
        } else {
            options.layout
        };
        Options {
            layout: self.chosen.unwrap_or(by_default),
            groups_by_state: false,
            ..options
        }
    }

    pub fn choose(&mut self, layout: Layout) {
        self.chosen = Some(layout);
    }

    /// What to do for the files that change in `range` to be in order, if they are laid out by it
    /// and `Event::FilesOrdered` isn't still to come.
    pub fn want_order(&mut self, layout: Layout, range: &DiffRange) -> Option<WantedOrder> {
        if layout != Layout::Ordered {
            return None;
        }
        if let Some(order) = self.orders.get(range) {
            return order.clone().map(WantedOrder::Known);
        }
        self.orders.insert(range.clone(), None);
        let (from, to) = range.clone();
        Some(WantedOrder::Ask(Box::new(Command::OrderFiles { from, to })))
    }

    /// Takes the answer of `Event::FilesOrdered`. An order that failed is asked for again the next
    /// time that it is wanted.
    pub fn ordered(
        &mut self,
        range: DiffRange,
        paths: Result<Vec<String>, String>,
    ) -> Result<Vec<BString>, String> {
        let paths = paths.inspect_err(|_| {
            self.orders.remove(&range);
        })?;
        let paths: Vec<_> = paths.into_iter().map(BString::from).collect();
        self.orders.insert(range, Some(paths.clone()));
        Ok(paths)
    }
}

/// The working tree's files with changes, for a frontend that also lays them out in order. Unlike
/// a commit's, their order changes as they are edited.
#[derive(Debug)]
pub struct WorkingTreeFiles {
    pub tree: FileTree,
    ordering: Ordering,
    /// Why the last ask failed, which every refresh would otherwise report again.
    failure: Option<String>,
}

/// Whether the order is asked for. Only one ask runs at a time, as an older answer could come after
/// a newer one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Ordering {
    Idle,
    Asked,
    /// The files may have changed since it was asked for.
    Outdated,
}

impl AsRef<FileTree> for WorkingTreeFiles {
    fn as_ref(&self) -> &FileTree {
        &self.tree
    }
}

impl AsMut<FileTree> for WorkingTreeFiles {
    fn as_mut(&mut self) -> &mut FileTree {
        &mut self.tree
    }
}

impl WorkingTreeFiles {
    pub fn new(options: Options) -> Self {
        Self {
            tree: FileTree::new(options),
            ordering: Ordering::Idle,
            failure: None,
        }
    }

    /// Takes the files that a refresh found. Gives the command for their order, even if they are
    /// the same files, as what is in them may have changed.
    pub fn refresh(&mut self, files: Vec<File>) -> Option<Command> {
        self.tree.refresh(files);
        self.want_order()
    }

    /// Gives the command for their order, if they are laid out by it.
    pub fn lay_out(&mut self, layout: Layout) -> Option<Command> {
        self.tree.set_layout(layout);
        self.failure = None;
        self.want_order()
    }

    fn want_order(&mut self) -> Option<Command> {
        if self.tree.layout() != Layout::Ordered || self.tree.files().is_empty() {
            return None;
        }
        if self.ordering != Ordering::Idle {
            self.ordering = Ordering::Outdated;
            return None;
        }
        self.ordering = Ordering::Asked;
        Some(Command::OrderUncommittedFiles)
    }

    /// Takes the answer of `Event::UncommittedFilesOrdered`. Gives whether it changes the rows, and
    /// the command to ask again if the files may have changed meanwhile. A failure is given once,
    /// until another follows it or the files are laid out again.
    pub fn ordered(
        &mut self,
        paths: Result<Vec<String>, String>,
    ) -> (Result<bool, String>, Option<Command>) {
        let ordering = std::mem::replace(&mut self.ordering, Ordering::Idle);
        let again = (ordering == Ordering::Outdated)
            .then(|| self.want_order())
            .flatten();
        let changed = paths.map(|paths| {
            let paths = paths.into_iter().map(BString::from).collect();
            self.tree.set_order(paths)
        });
        if self.tree.layout() != Layout::Ordered {
            return (Ok(false), again);
        }
        let failure = changed.as_ref().err().cloned();
        let is_known = failure.is_some() && failure == self.failure;
        self.failure = failure;
        (if is_known { Ok(false) } else { changed }, again)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    #[test]
    fn asks_for_an_order_once_unless_it_fails() {
        let mut layout = CommitLayout::default();
        let range = (Some("a".to_owned()), "b".to_owned());
        assert!(layout.want_order(Layout::Flat, &range).is_none());
        assert!(matches!(
            layout.want_order(Layout::Ordered, &range),
            Some(WantedOrder::Ask(command)) if matches!(
                &*command,
                Command::OrderFiles { from: Some(from), to } if from == "a" && to == "b"
            )
        ));
        assert!(layout.want_order(Layout::Ordered, &range).is_none());

        let failed = layout.ordered(range.clone(), Err("no order".into()));
        assert_eq!(failed, Err("no order".into()));
        assert!(matches!(
            layout.want_order(Layout::Ordered, &range),
            Some(WantedOrder::Ask(_))
        ));

        let paths = vec![BString::from("z"), "a".into()];
        let answered = layout.ordered(range.clone(), Ok(vec!["z".into(), "a".into()]));
        assert_eq!(answered.as_ref(), Ok(&paths));
        assert!(matches!(
            layout.want_order(Layout::Ordered, &range),
            Some(WantedOrder::Known(known)) if known == paths
        ));
    }

    #[test]
    fn lays_out_by_order_where_there_is_one_until_another_layout_is_chosen() {
        let mut layout = CommitLayout::default();
        let laid_out =
            |layout: &CommitLayout, can_order| layout.options(Options::default(), can_order).layout;
        assert_eq!(laid_out(&layout, false), Layout::Tree);
        assert_eq!(laid_out(&layout, true), Layout::Ordered);
        layout.choose(Layout::Flat);
        assert_eq!(laid_out(&layout, true), Layout::Flat);
    }

    #[test]
    fn orders_the_working_trees_files_again_on_every_refresh_one_ask_at_a_time() {
        let mut files = WorkingTreeFiles::new(Options::default());
        let changed = || {
            ["a", "b"].map(|path| File {
                path: path.into(),
                previous_path: None,
                short_status: *b" M",
                conflict_marker_size: poorgit_git::MARKER_SIZE,
                is_generated: false,
                stamp: None,
            })
        };
        let asks =
            |command: &Option<Command>| matches!(command, Some(Command::OrderUncommittedFiles));
        let order = |paths: [&str; 2]| Ok(paths.map(String::from).to_vec());
        assert!(files.refresh(changed().to_vec()).is_none());
        assert!(asks(&files.lay_out(Layout::Ordered)));
        assert!(!asks(&files.refresh(changed().to_vec())), "one is running");

        let (is_new, again) = files.ordered(order(["b", "a"]));
        assert_eq!(is_new, Ok(true));
        assert!(asks(&again), "a refresh came while it ran");
        let (is_new, again) = files.ordered(order(["b", "a"]));
        assert_eq!(is_new, Ok(false), "the order is the same");
        assert!(!asks(&again));

        assert!(asks(&files.refresh(changed().to_vec())), "nothing changed");
        assert!(files.lay_out(Layout::Tree).is_none());
        let (is_new, again) = files.ordered(order(["a", "b"]));
        assert_eq!(is_new, Ok(false), "no longer shown");
        assert!(!asks(&again));
    }

    #[test]
    fn says_why_the_working_trees_files_have_no_order_once() {
        let mut files = WorkingTreeFiles::new(Options::default());
        files.lay_out(Layout::Ordered);
        let mut answer = |paths: Result<Vec<String>, &str>| {
            let (is_new, _) = files.ordered(paths.map_err(str::to_owned));
            is_new
        };
        assert_eq!(answer(Err("no order")), Err("no order".into()));
        assert_eq!(answer(Err("no order")), Ok(false), "on the next refresh");
        assert_eq!(answer(Err("another")), Err("another".into()));
        assert_eq!(answer(Ok(vec!["a".into()])), Ok(true));
        assert_eq!(answer(Err("another")), Err("another".into()));
        files.lay_out(Layout::Ordered);
        let (is_new, _) = files.ordered(Err("another".into()));
        assert_eq!(is_new, Err("another".into()), "asked for by the user");
    }
}

//! Filtering lists, and searching them and diffs.

use poorgit_config::FilterMode;
use poorgit_search::Filter;

use super::{App, Effect, Move, View};
use crate::keybindings::Key;
use crate::layout::Panel;
use crate::list::{FilterOn, List, ListState, rebuild_tree};
use crate::popup::Popup;
use crate::search::{Answer, Match, Search, SearchPrompt, Searched};

impl App {
    /// What `/` filters or searches.
    pub fn searched(&self) -> Option<Searched> {
        match self.popups.shown() {
            Some(Popup::Menu(_)) => return Some(Searched::Menu),
            Some(_) => return None,
            None => {}
        }
        if self.command_log.focused {
            return None;
        }
        if self.main_focused {
            return (self.shown_merge().is_none() && self.review_page().is_none())
                .then_some(Searched::Pane(self.focused_pane));
        }
        let view = self.view(self.focused);
        (view != View::Status).then_some(Searched::View(view))
    }

    /// What the list `searched` is filtered by.
    pub fn filter(&self, searched: Searched) -> Option<&Filter> {
        match (searched, self.popups.shown()) {
            (Searched::View(view), _) => match self.tree(view) {
                Some((tree, _)) => tree.filter(),
                None => self.listed(view)?.filter(),
            },
            (Searched::Menu, Some(Popup::Menu(menu))) => menu.items.filter(),
            _ => None,
        }
    }

    /// What `searched` is searched for, and the row of its selection.
    pub fn search(&self, searched: Searched) -> Option<(&Search, Option<usize>)> {
        match searched {
            Searched::View(view) => {
                let listed = self.listed(view)?;
                Some((listed.search()?, Some(listed.state().selected)))
            }
            Searched::Pane(id) => {
                let pane = self.pane(id);
                let cursor = pane.selection.map(|selection| selection.cursor);
                Some((pane.search.as_ref()?, cursor))
            }
            Searched::Menu => None,
        }
    }

    /// Opens the prompt, as lazygit starting a filter afresh, and reading all there is to search.
    pub(super) fn start_search(&mut self) -> Vec<Effect> {
        let Some(searched) = self.searched() else {
            return vec![];
        };
        // With the mouse ignored, they wouldn't see the button let go.
        self.commit_drag = None;
        self.pane_drag = None;
        self.prompt = Some(SearchPrompt::new(searched));
        match searched {
            Searched::View(view) if !searched.is_filtered() => {
                let len = self.list_len(self.focused);
                self.load_all_commits(view, len).into_iter().collect()
            }
            Searched::Pane(id) => match &self.pane(id).shown {
                Some(shown) if !shown.done => vec![self.pane_mut(id).read_all()],
                _ => vec![],
            },
            _ => self.filter_as_typed(),
        }
    }

    pub(super) fn prompt_key(&mut self, key: &Key) -> Vec<Effect> {
        if self.drives_filtered_menu(key) {
            return self.menu_key(key);
        }
        let Some(prompt) = &mut self.prompt else {
            return vec![];
        };
        let searched = prompt.searched;
        let history = self.search_history.entry(searched).or_default();
        let before = prompt.input.text().to_owned();
        let answer = prompt.key(key, &self.config.keybinding.universal, history);
        let text = prompt.input.text().to_owned();
        match answer {
            Answer::Typed if text == before => vec![],
            Answer::Typed => self.filter_as_typed(),
            Answer::Confirm if !text.is_empty() => {
                history.push(text.clone());
                self.prompt = None;
                if searched.is_filtered() {
                    vec![]
                } else {
                    self.set_search(searched, Some(&text));
                    self.go_to_match(searched, Match::Nearest)
                }
            }
            Answer::Confirm | Answer::Cancel => {
                self.prompt = None;
                if searched.is_filtered() {
                    self.set_filter(searched, "", false)
                } else {
                    self.set_search(searched, None);
                    vec![]
                }
            }
        }
    }

    /// Filters the list by what is in the prompt, from its first match.
    pub(super) fn filter_as_typed(&mut self) -> Vec<Effect> {
        let Some(prompt) = self.prompt.as_ref().filter(|it| it.searched.is_filtered()) else {
            return vec![];
        };
        let (searched, text) = (prompt.searched, prompt.input.text().to_owned());
        self.set_filter(searched, &text, true)
    }

    /// Shows only what matches `text` in the list `searched`, or everything if it is empty,
    /// selecting the first row, or keeping the selected item selected.
    pub(super) fn set_filter(
        &mut self,
        searched: Searched,
        text: &str,
        first: bool,
    ) -> Vec<Effect> {
        let filter = (!text.is_empty()).then(|| Filter {
            text: text.to_owned(),
            fuzzy: self.config.gui.filter_mode == FilterMode::Fuzzy,
        });
        let view = match (searched, self.popups.shown_mut()) {
            (Searched::View(view), _) => view,
            (Searched::Menu, Some(Popup::Menu(menu))) => {
                // As the fork's keybindings menu, `@` filters by the items' keys.
                let by_keys =
                    filter
                        .as_ref()
                        .filter(|_| menu.filters_as_typed)
                        .and_then(|filter| {
                            Some(Filter {
                                text: filter.text.strip_prefix('@')?.to_owned(),
                                fuzzy: filter.fuzzy,
                            })
                        });
                match by_keys {
                    Some(by_keys) => menu.items.set_filter_on(Some(by_keys), FilterOn::Keys),
                    None => menu.items.set_filter(filter),
                }
                if first {
                    menu.items.list = ListState::default();
                }
                return vec![];
            }
            _ => return vec![],
        };
        if let Some((tree, list)) = self.tree_mut(view) {
            if first {
                tree.set_filter(filter);
            } else {
                rebuild_tree(tree, list, |tree| tree.set_filter(filter));
            }
        } else if let Some(listed) = self.listed_mut(view) {
            listed.set_filter(filter);
        }
        if let Some(panel) = Panel::ALL
            .into_iter()
            .find(|&panel| self.view(panel) == view)
        {
            let (len, height) = (self.list_len(panel), self.panel_height(panel));
            if let Some(list) = self.list_mut(panel) {
                if first {
                    *list = ListState::default();
                }
                list.scroll_to_selection(len, height);
            }
        }
        self.show_selected_diff()
    }

    /// Searches `searched` for `text`, or ends its search.
    fn set_search(&mut self, searched: Searched, text: Option<&str>) {
        match searched {
            Searched::View(view) => {
                if let Some(listed) = self.listed_mut(view) {
                    listed.set_search(text);
                }
            }
            Searched::Pane(id) => self.pane_mut(id).set_search(text),
            Searched::Menu => {}
        }
    }

    /// A key that a search takes before what it is otherwise bound to, as gocui's
    /// `execKeybindings`.
    pub(super) fn search_key(&mut self, key: &Key) -> Option<Vec<Effect>> {
        let searched = self.searched()?;
        self.search(searched)?;
        let keys = &self.config.keybinding.universal;
        if keys.next_match.contains(key) {
            Some(self.go_to_match(searched, Match::Next))
        } else if keys.prev_match.contains(key) {
            Some(self.go_to_match(searched, Match::Previous))
        } else if keys.return_.contains(key) {
            self.set_search(searched, None);
            Some(vec![])
        } else {
            None
        }
    }

    fn go_to_match(&mut self, searched: Searched, to: Match) -> Vec<Effect> {
        // Focus may have moved on its own while the prompt was open.
        if self.searched() != Some(searched) {
            return vec![];
        }
        match searched {
            Searched::View(view) => {
                let Some(listed) = self.listed_mut(view) else {
                    return vec![];
                };
                let Some(row) = listed.go_to_match(to) else {
                    if listed.is_reading() {
                        self.awaited_match = Some((view, to));
                    }
                    return vec![];
                };
                self.focus_side_panel_at(self.focused, |list, len, height| {
                    list.select_only(row, len, height);
                })
            }
            Searched::Pane(_) => self.select_in_pane(Move::Match(to)),
            Searched::Menu => vec![],
        }
    }

    /// Goes to the match that was looked for in `view` before all of its commits were read.
    pub(super) fn go_to_awaited_match(&mut self, view: View) -> Vec<Effect> {
        match self.awaited_match.take_if(|(awaited, _)| *awaited == view) {
            // What is open may be about the selected commit.
            Some((_, to)) if !self.in_use() => self.go_to_match(Searched::View(view), to),
            _ => vec![],
        }
    }

    /// Goes to a match in the focused pane, once its diff is read to the end.
    pub(super) fn go_to_match_in_pane(&mut self, to: Match) -> Vec<Effect> {
        let id = self.focused_pane;
        let page = self.page(id);
        let wrap_diffs = self.config.gui.wrap_lines_in_diff_view;
        let columns = self.diff_area(id).map(|area| usize::from(area.width));
        let pane = self.pane_mut(id);
        if !pane.is_read() {
            pane.once_read = Some(Move::Match(to));
            return vec![pane.read_all()];
        }
        let wraps = (pane.shown.as_ref()).is_some_and(|shown| shown.diff.request.wraps(wrap_diffs));
        pane.once_read = None;
        pane.go_to_match(to, page, columns.filter(|_| !wraps))
    }
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;
    use std::sync::Arc;

    use poorgit_core::{
        BranchOp, Change, CheckoutOp, Command, DiscardOp, Event, Snapshot, Source, StashOp,
    };
    use poorgit_diff::FileInPatch;
    use poorgit_git::{Reset, ResetMode};
    use poorgit_term::Row;

    use crate::app::Message;
    use crate::app::tests::{
        OLDER_STASH, app_with, app_with_branches, app_with_commits, app_with_reflog_and_tags,
        app_with_stash, branch, changes, commit_render, commits_panel, diff_app, empty_snapshot,
        file, file_rows, files_read, focused_on, git_commit, key, keybindings, patch_status,
        pending_request, refresh, render_request, rendered, stash_effect, text_row, text_rows,
        type_text, wrapped_rows,
    };
    use crate::pane::PaneId;
    use crate::view;

    /// Filters or searches what has focus for `text`.
    fn search_for(app: &mut App, text: &str) -> Vec<Effect> {
        let mut effects = key(app, "/");
        type_text(app, text);
        effects.extend(key(app, "<enter>"));
        effects
    }

    /// lazygit's `ClearFilter` expands to the selected path.
    #[test]
    fn keeps_the_file_selected_that_a_filter_showed_in_a_collapsed_directory() {
        let files = ["a/b/x", "a/c", "z"].map(|path| file(b" M", path)).to_vec();
        let (mut app, _) = app_with(files.clone());
        let mut commit = app_with_commits(3, None);
        key(&mut commit, "4");
        key(&mut commit, "<enter>");
        files_read(&mut commit, "c0", Ok(changes("c1", files)));
        for app in [&mut app, &mut commit] {
            let selected = |app: &App| {
                let (tree, list) = app.tree(app.view(app.focused))?;
                let rows = tree.rows();
                Some(rows.get(list.selected)?.node.path().to_string())
            };
            key(app, "j");
            assert_eq!(selected(app).as_deref(), Some("a"));
            key(app, "<enter>");
            search_for(app, "x");
            key(app, ">");
            assert_eq!(selected(app).as_deref(), Some("a/b/x"));
            key(app, "<esc>");
            assert_eq!(selected(app).as_deref(), Some("a/b/x"));
        }
    }

    #[test]
    fn limits_a_directorys_diff_to_the_files_a_filter_shows() {
        let (mut app, _) = app_with(vec![
            file(b" M", "dir/apple"),
            file(b" M", "dir/banana"),
            file(b" M", "dir/pineapple"),
        ]);
        key(&mut app, "/");
        let mut paths = Arc::default();
        for letter in "apple".chars() {
            for effect in key(&mut app, &letter.to_string()) {
                if let Effect::Render { request, .. } = effect {
                    paths = request.paths;
                }
            }
        }
        assert_eq!(*paths, ["dir/apple", "dir/pineapple"]);
    }

    /// Whatever is selected is found by its place among the items shown, not among them all.
    #[test]
    fn acts_on_the_item_selected_in_a_filtered_list() {
        let mut app = app_with_stash();
        key(&mut app, "5");
        search_for(&mut app, "older");
        assert_eq!(key(&mut app, "d"), []);
        assert_eq!(
            key(&mut app, "<enter>"),
            [stash_effect(StashOp::Drop(OLDER_STASH.into()))],
            "its index in the stash"
        );
        assert!(
            app.pane(PaneId::Main)
                .pending_request()
                .is_some_and(|request| { request.source == Source::Stash(1) })
        );

        let mut app = app_with_reflog_and_tags();
        key(&mut app, "4");
        key(&mut app, "]");
        search_for(&mut app, "topic");
        key(&mut app, "C");
        assert_eq!(app.copied.hashes, ["r1"]);

        let mut app = app_with_branches();
        search_for(&mut app, "FEATURE");
        assert_eq!(
            app.list_len(Panel::Branches),
            0,
            "capitals match only capitals"
        );
        assert_eq!(key(&mut app, "<space>"), []);
        search_for(&mut app, "feature");
        let effects = key(&mut app, "<space>");
        assert!(
            effects.contains(&Effect::Core(Command::Change(Change::Branch(
                BranchOp::Checkout(CheckoutOp::Checkout("feature".into()))
            )))),
            "{effects:?}"
        );
    }

    /// lazygit's `FilterUpdatesWhenModelChanges` and `FilterPreservesSelectionOnModelChange`.
    #[test]
    fn filters_what_a_refresh_finds() {
        let mut app = app_with_branches();
        let names = |app: &App| -> Vec<String> {
            let shown = app.branches.shown_from(0);
            shown.map(|branch| branch.name.clone()).collect()
        };
        let refresh = |app: &mut App, branches: &[&str]| {
            app.update(Message::Core(Event::Refreshed(Ok(Box::new(Snapshot {
                branches: branches.iter().map(|name| branch(name, false)).collect(),
                ..empty_snapshot(Vec::new())
            })))));
        };
        refresh(&mut app, &["main", "to-a", "to-b"]);
        search_for(&mut app, "to-");
        key(&mut app, "j");
        refresh(&mut app, &["main", "to-a", "to-b", "other", "to-c"]);
        assert_eq!(names(&app), ["to-a", "to-b", "to-c"]);
        let selected = |app: &App| app.branches.selected().map(|branch| branch.name.clone());
        assert_eq!(selected(&app), Some("to-b".into()));
        refresh(&mut app, &["main", "to-a"]);
        assert_eq!(selected(&app), Some("to-a".into()));
        refresh(&mut app, &["main"]);
        assert_eq!(selected(&app), None);
        key(&mut app, "<esc>");
        assert_eq!(names(&app), ["main"]);
    }

    /// lazygit's `NestedFilter` and `FilterRemoteBranches`.
    #[test]
    fn keeps_a_lists_filter_under_a_subview() {
        let mut app = app_with_branches();
        key(&mut app, "]");
        search_for(&mut app, "orig");
        key(&mut app, "<enter>");
        assert_eq!(app.view(Panel::Branches), View::RemoteBranches);
        search_for(&mut app, "nothing");
        assert_eq!(app.list_len(Panel::Branches), 0);
        key(&mut app, "<esc>");
        assert_eq!(
            app.list_len(Panel::Branches),
            1,
            "escape ends the filter first"
        );
        key(&mut app, "<esc>");
        assert_eq!(app.view(Panel::Branches), View::Remotes);
        assert!(app.filter(Searched::View(View::Remotes)).is_some());
        key(&mut app, "2");
        key(&mut app, "3");
        assert!(app.filter(Searched::View(View::Remotes)).is_some());
        key(&mut app, "<esc>");
        assert!(app.filter(Searched::View(View::Remotes)).is_none());
    }

    /// lazygit's `FilterCommitFiles` and `FilterCommitFilesToggleDirectory`.
    #[test]
    fn acts_only_on_the_files_of_a_commit_a_filter_shows() {
        let mut app = commits_panel(3);
        key(&mut app, "<enter>");
        files_read(
            &mut app,
            "c0",
            Ok(changes(
                "c1",
                ["dir/apple", "dir/banana", "orange"]
                    .map(|path| file(b"M ", path))
                    .to_vec(),
            )),
        );
        search_for(&mut app, "apple");
        assert_eq!(file_rows(&app), ["dir", "dir/apple"]);
        assert_eq!(key(&mut app, "c"), []);
        assert_eq!(
            app.notice.as_deref(),
            Some("A directory can't be checked out while its files are filtered")
        );
        for toggle in ["<space>", "a"] {
            key(&mut app, toggle);
            assert_eq!(patch_status(&app, "dir/apple"), FileInPatch::Whole);
            assert_eq!(patch_status(&app, "dir/banana"), FileInPatch::None);
            key(&mut app, toggle);
            assert!(app.patch.is_none());
        }
        key(&mut app, "<esc>");
        assert!(app.commit_files.is_some(), "only the filter ends");
        assert_eq!(file_rows(&app).len(), 5);
    }

    /// lazygit's `FilterSearchHistory`.
    #[test]
    fn goes_through_what_was_searched_for_before() {
        let mut app = app_with_branches();
        search_for(&mut app, "main");
        search_for(&mut app, "feature");
        key(&mut app, "/");
        let text = |app: &App| {
            let prompt = app.prompt.as_ref();
            prompt.map_or(String::new(), |prompt| prompt.input.text().to_owned())
        };
        for (label, expected) in [
            ("<up>", "feature"),
            ("<up>", "main"),
            ("<up>", "main"),
            ("<down>", "feature"),
            ("<down>", ""),
            ("<down>", ""),
            ("<up>", "feature"),
        ] {
            key(&mut app, label);
            assert_eq!(text(&app), expected, "{label}");
        }
        assert_eq!(app.list_len(Panel::Branches), 1, "filtered by it");
        key(&mut app, "<esc>");
        assert_eq!(app.list_len(Panel::Branches), 2);
        key(&mut app, "2");
        key(&mut app, "/");
        key(&mut app, "<up>");
        assert_eq!(text(&app), "", "each list has its own");
    }

    /// lazygit's `PasteIntoSearchPrompt`.
    #[test]
    fn pastes_into_the_search_prompt() {
        let mut app = app_with_branches();
        key(&mut app, "/");
        app.update(Message::Paste("\nfeat\nure\n".into()));
        assert_eq!(app.list_len(Panel::Branches), 1, "filtered by both words");
        let pasted = app.prompt.as_ref().map(|prompt| prompt.input.text());
        assert_eq!(pasted, Some("feat ure"));
    }

    #[test]
    fn has_popups_wait_for_the_search_prompt() {
        let mut app = app_with_branches();
        key(&mut app, "/");
        app.alert("late".into());
        app.update(Message::Refresh);
        assert!(app.popups.shown().is_none());
        type_text(&mut app, "q");
        key(&mut app, "<esc>");
        assert!(matches!(app.popups.shown(), Some(Popup::Alert { .. })));
        assert_eq!(app.quit, None);
    }

    #[test]
    fn searches_commits() {
        let mut app = app_with_commits(400, None);
        key(&mut app, "4");
        key(&mut app, "j");
        search_for(&mut app, "c1");
        let selected = |app: &App| app.commits.listed.list.selected;
        assert_eq!(selected(&app), 1, "the first from the selected one on");
        assert_eq!(app.list_len(Panel::Commits), 400, "all still listed");
        let shown = key(&mut app, "n");
        assert_eq!(commit_render(&shown), Some("c10".into()));
        key(&mut app, "N");
        key(&mut app, "N");
        assert_eq!(selected(&app), 199, "round to the last");
        key(&mut app, "<esc>");
        assert!(app.search(Searched::View(View::Commits)).is_none());
        assert_eq!(selected(&app), 199);

        key(&mut app, "v");
        key(&mut app, "j");
        search_for(&mut app, "SUBJECT");
        assert_eq!(selected(&app), 200, "nothing has it in capitals");
        search_for(&mut app, "subject c5");
        assert_eq!(app.commits.listed.list.selected_range(), 5..=5);
    }

    #[test]
    fn goes_to_a_match_among_the_commits_read_since() {
        let load = |app: &mut App| {
            let commits = (0..6000).map(|index| git_commit(&format!("c{index}"), &[]));
            let mut snapshot = empty_snapshot(Vec::new());
            snapshot.commits = commits.collect::<Vec<_>>().into();
            snapshot.commit_limit = None;
            app.update(Message::Core(Event::Refreshed(Ok(Box::new(snapshot)))))
        };
        let started = |text: &str| {
            let mut app = app_with_commits(300, Some(300));
            key(&mut app, "4");
            app.commits.listed.list.selected = 150;
            let effects = search_for(&mut app, text);
            assert_eq!(
                effects.first(),
                Some(&Effect::Core(Command::LoadAllCommits))
            );
            app
        };
        let mut app = started("c10");
        assert_eq!(
            app.commits.listed.list.selected, 150,
            "it may not be the next"
        );
        load(&mut app);
        assert_eq!(app.commits.listed.list.selected, 1000);
        load(&mut app);
        assert_eq!(app.commits.listed.list.selected, 1000, "only once");

        let mut app = started("c5000");
        load(&mut app);
        assert_eq!(app.commits.listed.list.selected, 5000);
        assert_eq!(pending_request(&app).source, Source::Commit("c5000".into()));

        let app = started("c200");
        assert_eq!(app.commits.listed.list.selected, 200, "found already");

        for (done, selected) in [("j", 151), ("<esc>", 150), ("v", 150), ("d", 150)] {
            let mut app = started("c5000");
            key(&mut app, done);
            load(&mut app);
            assert_eq!(app.commits.listed.list.selected, selected, "after {done}");
        }
    }

    #[test]
    fn draws_a_match_far_off_screen() {
        let mut app = diff_app(|config| config.gui.wrap_lines_in_diff_view = false);
        let request = refresh(&mut app);
        let line = format!("needle{}", " needle".repeat(30_000));
        rendered(&mut app, &request, 0, text_rows(&line), true);
        key(&mut app, "0");
        search_for(&mut app, "needle");
        let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, 40))
            .expect("a terminal");

        terminal
            .draw(|frame| view::draw(frame, &app))
            .expect("drawn");
    }

    /// lazygit's `SearchALongDiff` and `RerenderTheSearchedMainView`.
    #[test]
    fn searches_the_whole_of_a_focused_diff() {
        let (mut app, effects) = app_with(vec![file(b" M", "file1")]);
        let request = render_request(&effects);
        let diff: Vec<Row> = (0..300)
            .map(|row| text_row(&format!("line {row}"), Vec::new()))
            .collect();
        key(&mut app, "0");
        rendered(&mut app, &request, 0, diff[..100].to_vec(), false);
        assert_eq!(
            search_for(&mut app, "line 25"),
            [app.main.read_all(), app.main.read_all()]
        );
        rendered(&mut app, &request, 100, diff[100..].to_vec(), true);
        let current = |app: &App| {
            let (search, cursor) = app.search(Searched::Pane(PaneId::Main))?;
            Some((search.place(search.current(cursor))?.0, search.len()))
        };
        assert_eq!(current(&app), Some((25, 11)));
        assert!(app.main.visible_rows(app.page(PaneId::Main)).contains(&25));
        key(&mut app, "n");
        assert_eq!(current(&app), Some((250, 11)));
        assert!(app.main.visible_rows(app.page(PaneId::Main)).contains(&250));

        let offset = app.main.offset;
        let request = refresh(&mut app);
        rendered(&mut app, &request, 0, diff[..260].to_vec(), true);
        assert_eq!(current(&app).map(|(_, count)| count), Some(11));
        assert_eq!(app.main.offset, offset, "searched where it is");

        key(&mut app, "<esc>");
        assert!(app.main_focused, "the search ends first");
        assert_eq!(current(&app), None);

        search_for(&mut app, "line");
        key(&mut app, "<esc>");
        search_for(&mut app, "line");
        assert!(current(&app).is_some());
        app.main.clear();
        assert_eq!(current(&app), None, "nothing is shown to match");
        key(&mut app, "1");
        assert!(app.main.search.is_none(), "it ends with the focus");
    }

    #[test]
    fn shows_the_line_of_a_match_in_a_row_taller_than_the_pane() {
        let text = format!("{}needle{}", "word ".repeat(900), " word".repeat(900));
        let mut app = focused_on(wrapped_rows(&text, 20), true);
        search_for(&mut app, "needle");
        let page = app.page(PaneId::Main);
        let shown = (0..page).filter_map(|y| {
            let (row, line) = app.main.line_at(y, page)?;
            row.text.get(row.lines.get(line)?.clone())
        });
        assert!(shown.collect::<String>().contains("needle"));
    }

    #[test]
    fn goes_to_a_match_once_a_diff_being_loaded_arrives() {
        for slow in [true, false] {
            let (mut app, effects) = app_with(vec![file(b" M", "a"), file(b" M", "b")]);
            let request = render_request(&effects);
            rendered(&mut app, &request, 0, text_rows("one\ntwo\nneedle"), true);
            let request = render_request(&key(&mut app, ">"));
            if slow {
                app.update(Message::RenderSlow {
                    pane: PaneId::Main,
                    request: request.clone(),
                });
            }
            key(&mut app, "0");
            search_for(&mut app, "needle");
            let rows: Vec<Row> = (0..200)
                .map(|row| text_row(if row == 150 { "needle" } else { "line" }, Vec::new()))
                .collect();
            rendered(&mut app, &request, 0, rows[..100].to_vec(), false);
            rendered(&mut app, &request, 100, rows[100..].to_vec(), true);
            let visible = app.main.visible_rows(app.page(PaneId::Main));
            assert!(visible.contains(&150), "{visible:?}");
        }
    }

    #[test]
    fn scrolls_sideways_to_a_match() {
        let mut app = diff_app(|config| config.gui.wrap_lines_in_diff_view = false);
        let request = refresh(&mut app);
        let long = format!("{}needle{}", " ".repeat(200), " ".repeat(200));
        rendered(
            &mut app,
            &request,
            0,
            text_rows(&format!("{long}\nneedle")),
            true,
        );
        key(&mut app, "0");
        let columns = app
            .diff_area(PaneId::Main)
            .map_or(0, |area| usize::from(area.width));
        search_for(&mut app, "needle");
        assert_eq!(app.main.left, 200 - columns / 3);
        key(&mut app, "n");
        assert_eq!(app.main.left, 0);
    }

    /// lazygit's `FilterMenu` and `FilterMenuCancelFilterWithEscape`.
    #[test]
    fn filters_a_menu() {
        let mut app = commits_panel(3);
        key(&mut app, "g");
        search_for(&mut app, "hard");
        let menu = |app: &App| match app.popups.shown() {
            Some(Popup::Menu(menu)) => menu
                .items
                .shown_from(0)
                .map(|item| item.label.clone())
                .collect(),
            _ => Vec::new(),
        };
        assert_eq!(menu(&app), ["Hard reset"]);
        key(&mut app, "<esc>");
        assert_eq!(menu(&app).len(), 3);
        search_for(&mut app, "hard");
        let effects = key(&mut app, "<enter>");
        assert!(
            matches!(
                &effects[..],
                [Effect::Core(Command::Change(Change::Discard {
                    op: DiscardOp::Reset(Reset::To {
                        mode: ResetMode::Hard,
                        ..
                    }),
                    ..
                }))]
            ),
            "{effects:?}"
        );
        assert!(app.popups.shown().is_none());
    }

    #[test]
    fn searches_neither_the_status_nor_the_command_log() {
        let (mut app, _) = app_with(vec![file(b" M", "a")]);
        key(&mut app, "1");
        key(&mut app, "/");
        assert!(app.prompt.is_none());
    }

    /// lazygit's `OptionsMenuAction`.
    #[test]
    fn lists_the_keys_that_work_where_focus_is() {
        let (mut app, _) = app_with(vec![file(b" M", "a")]);
        assert_eq!(key(&mut app, "?"), []);
        let items = keybindings(&app);
        for item in [
            ("Local", "<space>", "Stage"),
            ("Local", "a", "Stage all"),
            ("Local", "c", "Commit"),
            ("Global", "q", "Quit"),
            ("Global", "?", "Open keybindings menu"),
            ("Navigation", ".", "Next page"),
        ] {
            let (section, key, label) = item;
            assert!(
                items.contains(&(section, key.into(), label.into())),
                "{item:?} in {items:?}"
            );
        }
        let mut sections: Vec<_> = items.iter().map(|(section, ..)| *section).collect();
        sections.dedup();
        assert_eq!(sections, ["Local", "Global", "Navigation"]);
        let labels: Vec<_> = items.iter().map(|(_, _, label)| label).collect();
        assert!(!labels.iter().any(|label| label.is_empty()), "{labels:?}");
    }
}

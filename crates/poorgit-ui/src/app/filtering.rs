//! Filtering the log by a path or an author, as lazygit's filtering mode.

use poorgit_config::ScreenMode;
use poorgit_core::{COMMIT_LIMIT, Command, GraphedCommits};
use poorgit_git::LogFilter;
use poorgit_git::bstr::BString;

use super::{
    APPLYING_FILTER, Action, App, BranchCommits, CommitAction, Effect, RebaseAction, View,
};
use crate::commits::CommitList;
use crate::layout::Panel;
use crate::popup::{Chosen, Confirmed, Prompted};

/// The filter of the log, while the commits panel lists only what it leaves.
#[derive(Debug)]
pub struct Filtering {
    filter: LogFilter,
    /// All the commits, which refreshes go on reading.
    all: CommitList,
    /// Whether what the filter leaves has been read, at least once.
    applied: bool,
    /// Whether it is being read.
    reading: bool,
    /// Whether it has to be read again, once what is being read is there or at the next refresh.
    stale: bool,
}

impl Filtering {
    /// What the footer says.
    pub fn status(&self) -> String {
        format!("Filtering by '{}'", name(&self.filter))
    }
}

fn name(filter: &LogFilter) -> String {
    match filter {
        LogFilter::Path(path) => path.to_string(),
        LogFilter::Author(author) => author.clone(),
    }
}

fn load(filter: &LogFilter, limit: Option<usize>) -> Effect {
    Effect::Core(Command::LoadFilteredCommits {
        filter: filter.clone(),
        limit,
    })
}

impl App {
    /// lazygit's `FilteringMenuAction`.
    pub(super) fn open_filter_menu(&mut self) {
        let mut offered = Vec::new();
        match self.view(self.panels.focused) {
            View::Files | View::CommitFiles => offered.extend(
                (self.focused_node().map(|node| node.path().to_owned()))
                    .filter(|path| !path.is_empty() && path != ".")
                    .map(LogFilter::Path),
            ),
            View::Commits => offered.extend(
                (self.selected_commit())
                    .map(|commit| format!("{} <{}>", commit.author_name, commit.author_email))
                    .map(LogFilter::Author),
            ),
            _ => {}
        }
        let mut items: Vec<(String, Option<char>, Chosen)> = offered
            .into_iter()
            .map(|filter| {
                let label = format!("Filter by '{}'", name(&filter));
                (label, None, Chosen::FilterLog(Some(filter)))
            })
            .collect();
        let prompt = |title: &str, then| Chosen::Prompt {
            title: title.into(),
            then,
        };
        items.extend([
            (
                "Enter path to filter by".into(),
                None,
                prompt("Enter path:", Prompted::FilterByPath),
            ),
            (
                "Enter author to filter by".into(),
                None,
                prompt("Enter author:", Prompted::FilterByAuthor),
            ),
        ]);
        if self.panels.filtering.is_some() {
            items.push(("Stop filtering".into(), None, Chosen::FilterLog(None)));
        }
        self.open_menu("Filtering", items);
    }

    /// Lists only the commits that `filter` leaves from now on, or all of them again.
    pub(super) fn filter_log(&mut self, filter: Option<LogFilter>) -> Vec<Effect> {
        match filter {
            Some(filter) => self.start_filtering(filter),
            None => self.stop_filtering(),
        }
    }

    fn start_filtering(&mut self, filter: LogFilter) -> Vec<Effect> {
        let shown = std::mem::take(&mut self.panels.commits);
        let all = match self.take_filtering() {
            Some(before) => before.all,
            None => shown,
        };
        self.panels.commits.limit = Some(COMMIT_LIMIT);
        self.statuses.start(APPLYING_FILTER);
        let mut effects = vec![load(&filter, self.panels.commits.limit)];
        self.panels.filtering = Some(Filtering {
            filter,
            all,
            applied: false,
            reading: true,
            stale: false,
        });
        if self.panels.screen_mode == ScreenMode::Normal {
            self.panels.screen_mode = ScreenMode::Half;
        }
        effects.extend(self.filter_branch_commits());
        self.focus_commits(|_, _, _| {});
        effects.extend(self.show_selected_diff());
        effects
    }

    /// Lists every commit again, with the one selected still selected, if it is among those read.
    pub(super) fn stop_filtering(&mut self) -> Vec<Effect> {
        let selected = self.selected_commit().map(|commit| commit.hash.clone());
        let Some(before) = self.take_filtering() else {
            return vec![];
        };
        self.panels.commits = before.all;
        if self.panels.screen_mode == ScreenMode::Half {
            self.panels.screen_mode = ScreenMode::Normal;
        }
        let height = self.panel_height(Panel::Commits);
        let list = &mut self.panels.commits.listed.list;
        list.range = None;
        let len = self.panels.commits.listed.items.len();
        if let Some(place) = selected.and_then(|hash| self.position_of(&hash)) {
            self.panels.commits.listed.list.select(place, len, height);
        } else {
            self.panels
                .commits
                .listed
                .list
                .scroll_as_little(len, height);
        }
        let mut effects = self.show_selected_diff();
        effects.extend(self.filter_branch_commits());
        effects
    }

    fn take_filtering(&mut self) -> Option<Filtering> {
        let filtering = self.panels.filtering.take()?;
        if !filtering.applied {
            self.statuses.stop(APPLYING_FILTER);
        }
        Some(filtering)
    }

    pub(super) fn log_filter(&self) -> Option<&LogFilter> {
        self.panels
            .filtering
            .as_ref()
            .map(|filtering| &filtering.filter)
    }

    /// Reads the commits shown of a branch again, as the filter has them.
    fn filter_branch_commits(&mut self) -> Option<Effect> {
        let filter = self.log_filter().cloned();
        let shown = self.panels.branch_commits.as_mut()?;
        shown.of.filter = filter;
        Some(BranchCommits::reload(shown))
    }

    /// The commits as a refresh reads them, whether or not the panel lists only some.
    pub(super) fn all_commits(&self) -> &CommitList {
        match &self.panels.filtering {
            Some(filtering) => &filtering.all,
            None => &self.panels.commits,
        }
    }

    pub(super) fn all_commits_mut(&mut self) -> &mut CommitList {
        match &mut self.panels.filtering {
            Some(filtering) => &mut filtering.all,
            None => &mut self.panels.commits,
        }
    }

    /// Whether commit `hash` is among those read, listed or not.
    pub(super) fn is_known_commit(&self, hash: &str) -> bool {
        let mut all = self.all_commits().listed.items.iter();
        all.any(|commit| commit.hash == hash) || self.position_of(hash).is_some()
    }

    /// Whether to read the commits that a refresh doesn't give again. Filtering them can be a walk
    /// through the whole history, so that is only for a log that may have changed.
    pub(super) fn must_read_commits_again(&self, log_may_have_changed: bool) -> bool {
        (self.panels.filtering.as_ref())
            .is_none_or(|filtering| log_may_have_changed || filtering.stale)
    }

    /// Has the next refresh read what the filter leaves again, whether or not the log changed.
    pub(super) fn filter_again_after_refresh(&mut self) {
        if let Some(filtering) = &mut self.panels.filtering {
            filtering.stale = true;
        }
    }

    /// Reads what the filter leaves again. Only once at a time, as it can take longer than it does
    /// for the next refresh to come.
    pub(super) fn refresh_filtered(&mut self) -> Option<Effect> {
        let limit = self.panels.commits.limit;
        let filtering = self.panels.filtering.as_mut()?;
        if std::mem::replace(&mut filtering.reading, true) {
            filtering.stale = true;
            return None;
        }
        filtering.stale = false;
        Some(load(&filtering.filter, limit))
    }

    /// Reads all that the filter leaves.
    pub(super) fn load_all_filtered(&mut self) -> Option<Effect> {
        let filtering = self.panels.filtering.as_mut()?;
        filtering.reading = true;
        Some(load(&filtering.filter, None))
    }

    pub(super) fn filtered_commits_loaded(
        &mut self,
        filter: &LogFilter,
        limit: Option<usize>,
        result: Result<GraphedCommits, String>,
    ) -> Vec<Effect> {
        let height = self.panel_height(Panel::Commits);
        let Some(filtering) = (self.panels.filtering.as_mut()).filter(|it| it.filter == *filter)
        else {
            return vec![];
        };
        filtering.reading = false;
        if !std::mem::replace(&mut filtering.applied, true) {
            self.statuses.stop(APPLYING_FILTER);
        }
        let branch_heads = filtering.all.stack_branch_heads.clone();
        let stale = std::mem::take(&mut filtering.stale);
        match result {
            Ok(_) if self.panels.commits.has_more_than(limit) => {}
            Ok(read) => {
                self.panels.commits.set(read, limit, height);
                self.panels.commits.stack_branch_heads = branch_heads;
            }
            Err(error) => {
                self.notice = Some(error);
                self.filter_again_after_refresh();
            }
        }
        let mut effects = self.show_selected_diff();
        effects.extend(self.go_to_awaited_match(View::Commits));
        if stale {
            effects.extend(self.refresh_filtered());
        }
        effects
    }

    /// The paths to show the diff of the selected commits of `list` at: none, for all of them,
    /// unless the log is filtered by path. A file that was renamed since is at its old one too.
    pub(super) fn filtered_paths(&self, list: &CommitList) -> Vec<BString> {
        let Some(path) = self.filtered_path() else {
            return Vec::new();
        };
        let mut paths = Vec::new();
        for commit in list.listed.selected_items() {
            let changed = match &*commit.renamed_paths {
                [] => std::slice::from_ref(path),
                renamed => renamed,
            };
            for path in changed {
                if !paths.contains(path) {
                    paths.push(path.clone());
                }
            }
        }
        paths
    }

    /// The path the log is filtered by, if it is by one.
    pub(super) fn filtered_path(&self) -> Option<&BString> {
        match self.log_filter()? {
            LogFilter::Path(path) => Some(path),
            LogFilter::Author(_) => None,
        }
    }

    /// Offers to stop filtering before `action`, if it is about other commits than those
    /// selected, which the filter may hide, as lazygit's `OutsideFilterMode`.
    pub(super) fn needs_every_commit(&mut self, action: Action) -> bool {
        if self.panels.filtering.is_none() {
            return false;
        }
        let why = match action {
            Action::Rebase(
                RebaseAction::SquashDown
                | RebaseAction::Fixup
                | RebaseAction::MoveDown
                | RebaseAction::MoveUp,
            ) if self.view(self.panels.focused) == View::Commits => {
                "This is about the commit next to the selected one"
            }
            Action::Commit(CommitAction::BisectOptions) => "A bisect goes from commit to commit",
            _ => return false,
        };
        self.confirm(
            "Command not available",
            format!("{why}, which the filter may hide. Stop filtering?"),
            Confirmed::StopFiltering,
        );
        true
    }
}

#[cfg(test)]
mod tests {
    use poorgit_core::{DiffRange, Event, Snapshot, Source};
    use pretty_assertions::assert_eq;

    use super::super::tests::{
        app_with, app_with_branches, app_with_commits, changes, commits_panel, confirm_title,
        empty_snapshot, file, files_read, git_commit, key, labels_shown, pending_request,
        selected_commit, type_text,
    };
    use super::super::{CommitsOf, Message, Mode};
    use super::*;

    fn by_path(path: &str) -> LogFilter {
        LogFilter::Path(path.into())
    }

    fn filtered(app: &mut App, filter: &LogFilter, hashes: &[&str]) -> Vec<Effect> {
        let commits = hashes.iter().map(|hash| git_commit(hash, &[])).collect();
        app.update(Message::Core(Event::FilteredCommitsLoaded {
            filter: filter.clone(),
            limit: Some(COMMIT_LIMIT),
            result: Ok(GraphedCommits {
                commits,
                ..GraphedCommits::default()
            }),
        }))
    }

    fn listed(app: &App) -> Vec<&str> {
        let commits = app.panels.commits.listed.items.iter();
        commits.map(|commit| commit.hash.as_str()).collect()
    }

    /// The commits panel of `count` commits, filtered by `path` to those of `hashes`.
    fn filtered_app(count: usize, path: &str, hashes: &[&str]) -> App {
        let mut app = commits_panel(count);
        app.filter_log(Some(by_path(path)));
        filtered(&mut app, &by_path(path), hashes);
        app
    }

    fn refreshed(app: &mut App, hashes: &[&str]) -> Vec<Effect> {
        let commits: Vec<_> = hashes.iter().map(|hash| git_commit(hash, &[])).collect();
        app.update(Message::Core(Event::Refreshed(Ok(Box::new(Snapshot {
            commits: commits.into(),
            commit_limit: None,
            ..empty_snapshot(vec![])
        })))))
    }

    /// lazygit's `filter_by_path/select_file` and `keep_same_commit_selected_on_exit`.
    #[test]
    fn lists_only_the_commits_of_a_file_until_escape() {
        let (mut app, _) = app_with(vec![file(b" M", "dir/changed")]);
        refreshed(&mut app, &["c0", "c1", "c2", "c3"]);
        app.panels
            .files
            .tree
            .set_files(vec![file(b" M", "changed")]);
        key(&mut app, "<ctrl+s>");
        assert_eq!(
            labels_shown(&app),
            [
                "Filter by 'changed'",
                "Enter path to filter by",
                "Enter author to filter by"
            ]
        );
        let filter = by_path("changed");
        assert!(key(&mut app, "<enter>").contains(&load(&filter, Some(COMMIT_LIMIT))));
        assert_eq!(app.panels.focused, Panel::Commits);
        assert_eq!(app.panels.screen_mode, ScreenMode::Half);
        assert_eq!(app.mode(), Some(Mode::Filtering));

        filtered(&mut app, &by_path("another"), &["c0"]);
        assert!(listed(&app).is_empty(), "of a filter no longer wanted");
        filtered(&mut app, &filter, &["c1", "c3"]);
        assert_eq!(listed(&app), ["c1", "c3"]);
        key(&mut app, "j");
        let request = pending_request(&app);
        assert_eq!(request.source, Source::Commit("c3".into()));
        assert_eq!(*request.paths, ["changed"]);

        key(&mut app, "<esc>");
        assert_eq!(app.mode(), None);
        assert_eq!(app.panels.screen_mode, ScreenMode::Normal);
        assert_eq!(listed(&app), ["c0", "c1", "c2", "c3"]);
        assert_eq!(selected_commit(&app), Some("c3"));
        assert!(pending_request(&app).paths.is_empty());
    }

    #[test]
    fn goes_back_to_the_commit_selected_before_if_the_filter_left_none() {
        let mut app = commits_panel(4);
        key(&mut app, "j");
        app.filter_log(Some(by_path("nowhere")));
        filtered(&mut app, &by_path("nowhere"), &[]);
        assert_eq!(selected_commit(&app), None);
        key(&mut app, "<esc>");
        assert_eq!(selected_commit(&app), Some("c1"));
    }

    #[test]
    fn filters_by_the_selected_commits_author_or_what_is_typed() {
        let mut app = commits_panel(2);
        key(&mut app, "<ctrl+s>");
        assert_eq!(
            labels_shown(&app)[0],
            "Filter by 'Author Name <author@example.com>'"
        );
        key(&mut app, "<esc>");
        for (item, filter) in [
            (1, by_path("typed")),
            (2, LogFilter::Author("typed".into())),
        ] {
            key(&mut app, "<ctrl+s>");
            for _ in 0..item {
                key(&mut app, "<down>");
            }
            key(&mut app, "<enter>");
            type_text(&mut app, " typed ");
            let effects = key(&mut app, "<enter>");
            assert!(effects.contains(&load(&filter, Some(COMMIT_LIMIT))));
            key(&mut app, "<esc>");
        }
        key(&mut app, "<ctrl+s>");
        key(&mut app, "<down>");
        key(&mut app, "<enter>");
        key(&mut app, "<enter>");
        assert_eq!(app.mode(), None, "nothing typed");
    }

    #[test]
    fn reads_them_again_after_a_refresh_once_at_a_time() {
        let filter = by_path("file");
        let again = load(&filter, Some(COMMIT_LIMIT));
        let mut app = filtered_app(3, "file", &["c0", "c2"]);

        assert!(refreshed(&mut app, &["new", "c0"]).contains(&again));
        assert_eq!(listed(&app), ["c0", "c2"], "until they are read");
        assert_eq!(app.head_commit().as_deref(), Some("new"));
        for _ in 0..2 {
            assert!(!refreshed(&mut app, &["newer", "c0"]).contains(&again));
        }
        assert!(filtered(&mut app, &filter, &["new"]).contains(&again));
        assert!(!filtered(&mut app, &filter, &["newer"]).contains(&again));
        assert_eq!(listed(&app), ["newer"]);
    }

    #[test]
    fn reads_them_again_only_if_the_log_may_have_changed() {
        let filter = by_path("file");
        let again = load(&filter, Some(COMMIT_LIMIT));
        let mut app = filtered_app(3, "file", &["c0", "c2"]);
        refreshed(&mut app, &["c0", "c1"]);
        filtered(&mut app, &filter, &["c0"]);
        assert!(!refreshed(&mut app, &["c0", "c1"]).contains(&again));

        app.update(Message::Core(Event::FilteredCommitsLoaded {
            filter: filter.clone(),
            limit: Some(COMMIT_LIMIT),
            result: Err("no".into()),
        }));
        assert!(refreshed(&mut app, &["c0", "c1"]).contains(&again));
        filtered(&mut app, &filter, &["c0"]);

        app.set_log(poorgit_config::Log {
            order: poorgit_config::LogOrder::DateOrder,
            ..app.config.git.log
        });
        assert!(refreshed(&mut app, &["c0", "c1"]).contains(&again));
        filtered(&mut app, &filter, &["c0"]);

        app.refresh_asked_for();
        assert!(refreshed(&mut app, &["c0", "c1"]).contains(&again));
        filtered(&mut app, &filter, &["c0"]);
        assert!(!refreshed(&mut app, &["c0", "c1"]).contains(&again));
    }

    #[test]
    fn asks_to_stop_filtering_before_acting_on_a_neighbour() {
        let mut app = filtered_app(4, "file", &["c0", "c2"]);
        for pressed in ["s", "f", "<ctrl+j>"] {
            assert_eq!(key(&mut app, pressed), []);
            assert_eq!(confirm_title(&app), Some("Command not available"));
            key(&mut app, "<esc>");
        }
        key(&mut app, "j");
        key(&mut app, "d");
        assert_eq!(confirm_title(&app), Some("Drop commit"));
        key(&mut app, "<esc>");
        key(&mut app, "s");
        key(&mut app, "<enter>");
        assert_eq!(app.mode(), None);
        assert_eq!(selected_commit(&app), Some("c2"));
    }

    /// lazygit's `filter_by_path/show_diffs_for_renamed_file`.
    #[test]
    fn shows_a_renamed_file_under_the_names_it_had() {
        let mut app = filtered_app(3, "new", &["c0", "c1", "c2"]);
        app.panels.commits.listed.items[1].renamed_paths = vec!["old".into(), "new".into()];
        app.panels.commits.listed.items[2].renamed_paths = vec!["old".into()];
        let paths = |app: &App| pending_request(app).paths.to_vec();
        key(&mut app, "j");
        assert_eq!(paths(&app), ["old", "new"]);
        key(&mut app, "j");
        assert_eq!(paths(&app), ["old"]);
        key(&mut app, "<shift+up>");
        key(&mut app, "<shift+up>");
        assert_eq!(paths(&app), ["new", "old"]);
    }

    #[test]
    fn opens_a_commits_files_at_the_file() {
        let mut app = filtered_app(3, "dir/file", &["c1"]);
        key(&mut app, "<enter>");
        let files = ["a", "dir/file", "z"].map(|path| file(b"M ", path));
        files_read(&mut app, "c1", Ok(changes("c2", files.to_vec())));
        assert_eq!(app.view(Panel::Commits), View::CommitFiles);
        assert_eq!(pending_request(&app).path, "dir/file");
    }

    #[test]
    fn filters_a_branchs_commits_too() {
        let mut app = app_with_branches();
        app.filter_log(Some(by_path("file")));
        key(&mut app, "3");
        let of = CommitsOf {
            filter: Some(by_path("file")),
            ..CommitsOf::new("refs/heads/main")
        };
        assert_eq!(
            key(&mut app, "<enter>"),
            [Effect::Core(Command::LoadBranchCommits {
                of: of.clone(),
                limit: Some(COMMIT_LIMIT),
                reload: false,
            })]
        );
        app.update(Message::Core(Event::BranchCommitsLoaded {
            of,
            limit: Some(COMMIT_LIMIT),
            reload: false,
            result: Ok(vec![git_commit("c1", &[])].into()),
        }));
        assert_eq!(*pending_request(&app).paths, ["file"]);
        assert!(
            app.stop_filtering()
                .contains(&Effect::Core(Command::LoadBranchCommits {
                    of: CommitsOf::new("refs/heads/main"),
                    limit: Some(COMMIT_LIMIT),
                    reload: true,
                }))
        );
    }

    #[test]
    fn opens_only_the_branch_asked_for_last_as_the_filter_is_by_then() {
        let mut app = app_with_branches();
        let main = CommitsOf {
            filter: Some(by_path("file")),
            ..CommitsOf::new("refs/heads/main")
        };
        let feature = CommitsOf {
            reference: "refs/heads/feature".into(),
            ..main.clone()
        };
        let loaded = |app: &mut App, of: &CommitsOf| {
            app.update(Message::Core(Event::BranchCommitsLoaded {
                of: of.clone(),
                limit: Some(COMMIT_LIMIT),
                reload: false,
                result: Ok(vec![git_commit("c1", &[])].into()),
            }))
        };
        let shown = |app: &App| {
            app.panels
                .branch_commits
                .as_ref()
                .map(|shown| shown.of.clone())
        };
        app.filter_log(Some(by_path("file")));
        key(&mut app, "3");
        key(&mut app, "<enter>");
        key(&mut app, "j");
        key(&mut app, "<enter>");
        loaded(&mut app, &feature);
        assert_eq!(loaded(&mut app, &main), []);
        assert_eq!(shown(&app).as_ref(), Some(&feature));

        key(&mut app, "<esc>");
        key(&mut app, "<enter>");
        app.stop_filtering();
        let unfiltered = CommitsOf::new("refs/heads/feature");
        assert_eq!(
            loaded(&mut app, &feature),
            [Effect::Core(Command::LoadBranchCommits {
                of: unfiltered.clone(),
                limit: Some(COMMIT_LIMIT),
                reload: false,
            })]
        );
        assert_eq!(shown(&app), None);
        loaded(&mut app, &unfiltered);
        assert_eq!(shown(&app), Some(unfiltered));
    }

    #[test]
    fn limits_a_comparison_to_the_path() {
        let mut app = filtered_app(4, "file", &["c0", "c2"]);
        key(&mut app, "W");
        key(&mut app, "<enter>");
        app.update(Message::Core(Event::CommitNamed {
            name: "c0".into(),
            result: Ok("c0".into()),
        }));
        key(&mut app, "j");
        let request = pending_request(&app);
        let range: DiffRange = (Some("c0".into()), "c2".into());
        assert_eq!(request.source.range(), Some(range));
        assert_eq!(*request.paths, ["file"]);
    }

    #[test]
    fn reads_all_that_the_filter_leaves_near_the_end() {
        let mut app = app_with_commits(2, Some(COMMIT_LIMIT));
        let filter = by_path("file");
        app.filter_log(Some(filter.clone()));
        let hashes: Vec<String> = (0..COMMIT_LIMIT).map(|it| format!("c{it}")).collect();
        let hashes: Vec<&str> = hashes.iter().map(String::as_str).collect();
        filtered(&mut app, &filter, &hashes);
        assert!(key(&mut app, ">").contains(&load(&filter, None)));
    }
}

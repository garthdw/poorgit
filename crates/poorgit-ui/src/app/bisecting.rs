//! Finding the commit that brought a change, as lazygit's `BisectController`.

use poorgit_core::{BisectOp, BranchOp, Change, CheckoutOp, DefaultBisectTerm};
use poorgit_git::{Bisect, BisectState, BisectTerms, FoundCommit, short_hash};

use super::keys::ONLY_ONE;
use super::{App, Effect, View};
use crate::layout::Panel;
use crate::list::ListState;
use crate::popup::{Chosen, Confirmed, Prompted};
use crate::task::Task;

type Item = (String, Option<char>, Chosen);

fn step(label: String, key: char, op: BisectOp) -> Item {
    (label, Some(key), Chosen::Do(Task::Bisect(op)))
}

/// Items that mark `name` as either term, each doing the `op` of its term.
fn marks(terms: &BisectTerms, name: &str, op: impl Fn(String) -> BisectOp) -> [Item; 2] {
    [('b', &terms.new), ('g', &terms.old)]
        .map(|(key, term)| step(format!("Mark {name} as {term}"), key, op(term.clone())))
}

/// What to start a bisect with, by marking `revision`, called `name`.
fn starting_items(revision: &str, name: &str) -> Vec<Item> {
    let terms = BisectTerms::default();
    let mut items: Vec<Item> = [
        ('b', &terms.new, DefaultBisectTerm::Bad),
        ('g', &terms.old, DefaultBisectTerm::Good),
    ]
    .into_iter()
    .map(|(key, label, term)| {
        step(
            format!("Mark {name} as {label} (start bisect)"),
            key,
            BisectOp::Start {
                revision: revision.to_owned(),
                term,
            },
        )
    })
    .collect();
    items.push((
        "Choose bisect terms".into(),
        Some('t'),
        Chosen::Prompt {
            title: "Term for old/good commit:".into(),
            then: Prompted::OldBisectTerm,
        },
    ));
    items
}

/// What to do with `current`, the commit to test, and with the `selected` one.
fn testing_items(
    terms: &BisectTerms,
    current: &str,
    checked_out: bool,
    selected: Option<&str>,
) -> Vec<Item> {
    let name = format!("current commit ({})", short_hash(current));
    let mark = |term| BisectOp::Mark {
        revision: current.to_owned(),
        term,
    };
    let mut items = Vec::new();
    if !checked_out {
        items.push((
            format!("Check out {name}"),
            Some('c'),
            Chosen::Do(Task::Branch(BranchOp::Checkout(CheckoutOp::Checkout(
                current.to_owned(),
            )))),
        ));
    }
    items.extend(marks(terms, &name, mark));
    items.push(step(
        format!("Skip {name}"),
        's',
        BisectOp::Skip(current.to_owned()),
    ));
    if let Some(selected) = selected.filter(|&selected| selected != current) {
        items.push(step(
            format!("Skip selected commit ({})", short_hash(selected)),
            'S',
            BisectOp::Skip(selected.to_owned()),
        ));
    }
    items
}

impl App {
    pub(super) fn open_bisect_menu(&mut self) -> Vec<Effect> {
        if self.is_unfinished(|change| matches!(change, Change::Bisect(_))) {
            return self.refuse("Wait for the last step of the bisect, which may move it on");
        }
        let in_commits = self.view(self.focused) == View::Commits;
        let list = self.list(self.focused);
        let selects_several = list.is_some_and(ListState::selects_several);
        let selected = self.selected_to_bisect();
        let mut items = if let Some(bisect) = self.bisect.as_ref().filter(|it| it.is_searching()) {
            if !in_commits {
                return self.refuse("Bisecting is in progress: use the commits panel");
            }
            let BisectState::Testing {
                commit,
                checked_out,
            } = &bisect.state
            else {
                self.show_bisect_result();
                return vec![];
            };
            let selected = selected.filter(|_| !selects_several);
            let selected = selected.as_ref().map(|(revision, _)| revision.as_str());
            testing_items(&bisect.terms, commit, *checked_out, selected)
        } else if selects_several {
            return self.refuse(ONLY_ONE);
        } else {
            match (&self.bisect, selected) {
                (None, None) => return self.refuse("Select a commit to start a bisect with"),
                (None, Some((revision, name))) => starting_items(&revision, &name),
                (Some(_), None) => Vec::new(),
                (Some(bisect), Some((revision, name))) => {
                    let mark = |term| BisectOp::Mark {
                        revision: revision.clone(),
                        term,
                    };
                    let mut items = marks(&bisect.terms, &name, mark).to_vec();
                    if in_commits {
                        let skip = BisectOp::Skip(revision.clone());
                        items.push(step(format!("Skip {name}"), 's', skip));
                    }
                    items
                }
            }
        };
        if self.bisect.is_some() {
            items.push(("Reset bisect".into(), Some('r'), Chosen::ResetBisect));
        }
        self.open_menu("Bisect", items);
        vec![]
    }

    /// The commit, branch or tag selected, by its hash or full ref name, and what to call it.
    fn selected_to_bisect(&self) -> Option<(String, String)> {
        let view = self.view(self.focused);
        if let Some((reference, name)) = self.selected_ref() {
            let kind = if view == View::Tags { "tag" } else { "branch" };
            return Some((reference, format!("{kind} '{name}'")));
        }
        let hash = match view {
            // `HEAD`, detached.
            View::LocalBranches => &self.branches.selected()?.hash,
            view => self.selected_hash(view)?,
        };
        Some((hash.to_owned(), format!("commit {}", short_hash(hash))))
    }

    pub(super) fn ask_for_new_bisect_term(&mut self, old: String) {
        self.ask(
            "Term for new/bad commit:",
            "",
            Prompted::NewBisectTerm { old },
        );
    }

    /// Says which commit brought the change, or that git can't tell, and offers to end the bisect.
    fn show_bisect_result(&mut self) {
        let Some(BisectState::Found(commits)) = self.bisect.as_ref().map(|it| &it.state) else {
            return self.confirm(
                "Reset 'git bisect'",
                "Git can't go on with the commits marked. Do you want to reset 'git bisect'?",
                Confirmed::Do(Task::Bisect(BisectOp::Reset)),
            );
        };
        let found = match commits.len() {
            1 => "The following commit introduced the change:",
            _ => {
                "Some commits were skipped, so any of the following commits may have introduced \
                  the change:"
            }
        };
        let commits: Vec<String> = commits
            .iter()
            .map(|FoundCommit { hash, subject }| format!("{} {subject}", short_hash(hash)))
            .collect();
        let prompt = format!(
            "{found}\n\n{}\n\nDo you want to reset 'git bisect' now?",
            commits.join("\n")
        );
        self.confirm(
            "Bisect complete",
            prompt,
            Confirmed::Do(Task::Bisect(BisectOp::Reset)),
        );
    }

    pub(super) fn confirm_bisect_reset(&mut self) {
        self.confirm(
            "Reset 'git bisect'",
            "Are you sure you want to reset 'git bisect'?",
            Confirmed::Do(Task::Bisect(BisectOp::Reset)),
        );
    }

    pub(super) fn bisected(
        &mut self,
        op: &BisectOp,
        result: Result<Option<Bisect>, String>,
    ) -> Vec<Effect> {
        match result {
            Ok(bisect) => self.bisect = bisect,
            Err(error) => {
                self.alert(error);
                return vec![];
            }
        }
        let Some(bisect) = &self.bisect else {
            return vec![];
        };
        if let BisectOp::Skip(skipped) = op
            && self.bisect_looked_at.as_ref() != Some(skipped)
        {
            // The selection stays, for the user to go on skipping commits near it.
            self.bisect_looked_at = bisect.commit_to_look_at().map(str::to_owned);
        }
        let is_found = matches!(bisect.state, BisectState::Found(_));
        let mut effects = Vec::new();
        if bisect.is_searching() && self.view(self.focused) != View::Commits {
            effects = self.focus_commits(|_, _, _| {});
        }
        if is_found {
            // It may be the one tested last, which the user may have moved off since.
            self.bisect_looked_at = None;
            self.show_bisect_result();
        }
        effects
    }

    /// Takes the bisect of a refresh, and selects the commit to look at if that is another now.
    pub(super) fn bisect_refreshed(&mut self, bisect: Option<Bisect>) {
        self.bisect = bisect;
        let look_at = self.bisect.as_ref().and_then(Bisect::commit_to_look_at);
        if look_at == self.bisect_looked_at.as_deref() {
            return;
        }
        let look_at = look_at.map(str::to_owned);
        let place = look_at.as_deref().and_then(|hash| self.position_of(hash));
        self.bisect_looked_at = look_at;
        if let Some(place) = place {
            let height = self.panel_height(Panel::Commits);
            let len = self.commits.listed.items.len();
            self.commits.listed.list.select_only(place, len, height);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use poorgit_core::{Command, Event, Snapshot};
    use poorgit_git::BisectMark;
    use pretty_assertions::assert_eq;

    use super::super::tests::{
        app_with_branches, branch, commits_panel, confirm_title, empty_snapshot, git_commit, key,
        labels_shown, menu_labels, queue_changed, selected_commit, type_text,
    };
    use super::super::{Message, Mode};
    use super::*;

    fn bisect(state: BisectState, marks: &[(&str, BisectMark)]) -> Bisect {
        let marks: HashMap<String, BisectMark> = (marks.iter())
            .map(|&(hash, mark)| (hash.to_owned(), mark))
            .collect();
        Bisect {
            terms: BisectTerms::default(),
            state,
            marks,
            log_from: None,
        }
    }

    fn testing(commit: &str) -> Bisect {
        let state = BisectState::Testing {
            commit: commit.into(),
            checked_out: true,
        };
        bisect(state, &[(commit, BisectMark::Current)])
    }

    fn found(hashes: &[&str]) -> Bisect {
        let commits = hashes.iter().map(|&hash| FoundCommit {
            hash: hash.into(),
            subject: format!("subject {hash}"),
        });
        let state = BisectState::Found(commits.collect());
        bisect(state, &[(hashes[0], BisectMark::New)])
    }

    fn refreshed(app: &mut App, bisect: Option<Bisect>) {
        let commits: Vec<_> = (0..6)
            .map(|index| git_commit(&format!("c{index}"), &[]))
            .collect();
        app.update(Message::Core(Event::Refreshed(Ok(Box::new(Snapshot {
            commits: commits.into(),
            commit_limit: None,
            branches: vec![branch("main", true), branch("feature", false)],
            bisect,
            ..empty_snapshot(vec![])
        })))));
    }

    /// Git took `op`, which left `bisect` under way.
    fn done(app: &mut App, op: BisectOp, bisect: Option<Bisect>) {
        app.update(Message::Core(Event::Bisected {
            op,
            result: Ok(bisect.clone()),
        }));
        refreshed(app, bisect);
    }

    fn mark(revision: &str, term: &str) -> BisectOp {
        BisectOp::Mark {
            revision: revision.into(),
            term: term.into(),
        }
    }

    fn sent(op: BisectOp) -> [Effect; 1] {
        [Effect::Core(Command::Change(Change::Bisect(op)))]
    }

    fn prompt(app: &App) -> &str {
        match app.popups.shown() {
            Some(crate::popup::Popup::Confirm { prompt, .. }) => prompt,
            popup => panic!("{popup:?}"),
        }
    }

    /// lazygit's `bisect/basic`.
    #[test]
    fn marks_commits_until_the_one_is_found() {
        let mut app = commits_panel(6);
        key(&mut app, "b");
        assert_eq!(
            menu_labels(&app),
            [
                (Some('b'), "Mark commit c0 as bad (start bisect)".into()),
                (Some('g'), "Mark commit c0 as good (start bisect)".into()),
                (Some('t'), "Choose bisect terms".into()),
            ]
        );
        let start = BisectOp::Start {
            revision: "c0".into(),
            term: DefaultBisectTerm::Bad,
        };
        assert_eq!(key(&mut app, "b"), sent(start.clone()));
        let started = bisect(BisectState::Started, &[("c0", BisectMark::New)]);
        done(&mut app, start, Some(started));
        assert_eq!(app.mode(), Some(Mode::Bisecting));
        assert_eq!(selected_commit(&app), Some("c0"));

        key(&mut app, ">");
        key(&mut app, "b");
        assert_eq!(
            labels_shown(&app),
            [
                "Mark commit c5 as bad",
                "Mark commit c5 as good",
                "Skip commit c5",
                "Reset bisect"
            ]
        );
        assert_eq!(key(&mut app, "g"), sent(mark("c5", "good")));
        done(&mut app, mark("c5", "good"), Some(testing("c2")));
        assert_eq!(selected_commit(&app), Some("c2"));

        key(&mut app, "k");
        refreshed(&mut app, Some(testing("c2")));
        assert_eq!(selected_commit(&app), Some("c1"), "only the first time");
        key(&mut app, "b");
        assert_eq!(key(&mut app, "b"), sent(mark("c2", "bad")));
        done(&mut app, mark("c2", "bad"), Some(found(&["c2"])));
        assert_eq!(selected_commit(&app), Some("c2"));
        assert_eq!(confirm_title(&app), Some("Bisect complete"));
        assert_eq!(
            prompt(&app),
            "The following commit introduced the change:\n\nc2 subject c2\n\nDo you want to reset \
             'git bisect' now?"
        );
        key(&mut app, "<esc>");
        key(&mut app, "b");
        assert_eq!(key(&mut app, "<enter>"), sent(BisectOp::Reset));
        done(&mut app, BisectOp::Reset, None);
        assert_eq!(app.mode(), None);
    }

    /// lazygit's `bisect/skip`.
    #[test]
    fn skips_the_current_commit_or_the_selected_one_which_stays_selected() {
        let mut app = commits_panel(6);
        refreshed(&mut app, Some(testing("c2")));
        assert_eq!(selected_commit(&app), Some("c2"), "one started elsewhere");
        key(&mut app, "b");
        assert_eq!(
            labels_shown(&app),
            [
                "Mark current commit (c2) as bad",
                "Mark current commit (c2) as good",
                "Skip current commit (c2)",
                "Reset bisect"
            ]
        );
        assert_eq!(key(&mut app, "s"), sent(BisectOp::Skip("c2".into())));
        done(&mut app, BisectOp::Skip("c2".into()), Some(testing("c3")));
        assert_eq!(selected_commit(&app), Some("c3"));

        key(&mut app, "j");
        key(&mut app, "b");
        assert_eq!(key(&mut app, "S"), sent(BisectOp::Skip("c4".into())));
        done(&mut app, BisectOp::Skip("c4".into()), Some(testing("c1")));
        assert_eq!(selected_commit(&app), Some("c4"));

        key(&mut app, "v");
        key(&mut app, "k");
        key(&mut app, "b");
        assert!(!labels_shown(&app).contains(&"Skip selected commit (c4)".to_owned()));
        key(&mut app, "<esc>");
        done(&mut app, mark("c1", "bad"), Some(found(&["c1", "c2"])));
        assert!(prompt(&app).starts_with("Some commits were skipped"));
        assert!(prompt(&app).contains("c1 subject c1\nc2 subject c2"));
    }

    /// lazygit's `bisect/start_from_branches`.
    #[test]
    fn starts_from_the_branches_and_goes_on_in_the_commits() {
        let mut app = app_with_branches();
        key(&mut app, "b");
        assert_eq!(
            labels_shown(&app)[0],
            "Mark branch 'main' as bad (start bisect)"
        );
        key(&mut app, "<esc>");
        refreshed(&mut app, Some(bisect(BisectState::Started, &[])));
        key(&mut app, "j");
        key(&mut app, "b");
        assert_eq!(
            labels_shown(&app),
            [
                "Mark branch 'feature' as bad",
                "Mark branch 'feature' as good",
                "Reset bisect"
            ]
        );
        let feature = mark("refs/heads/feature", "bad");
        assert_eq!(key(&mut app, "b"), sent(feature.clone()));
        done(&mut app, feature, Some(testing("c3")));
        assert_eq!(app.focused, Panel::Commits);
        assert_eq!(selected_commit(&app), Some("c3"));
        key(&mut app, "3");
        assert_eq!(key(&mut app, "b"), []);
        assert_eq!(
            app.notice.as_deref(),
            Some("Bisecting is in progress: use the commits panel")
        );
    }

    #[test]
    fn starts_with_other_terms() {
        let mut app = commits_panel(3);
        key(&mut app, "b");
        key(&mut app, "t");
        type_text(&mut app, "fast");
        key(&mut app, "<enter>");
        type_text(&mut app, "slow");
        let terms = BisectTerms {
            old: "fast".into(),
            new: "slow".into(),
        };
        let start = BisectOp::StartWithTerms(terms.clone());
        assert_eq!(key(&mut app, "<enter>"), sent(start.clone()));
        let started = Bisect {
            terms,
            ..bisect(BisectState::Started, &[])
        };
        done(&mut app, start, Some(started));
        key(&mut app, "b");
        assert_eq!(
            labels_shown(&app)[..2],
            ["Mark commit c0 as slow", "Mark commit c0 as fast"]
        );
    }

    #[test]
    fn offers_to_check_out_the_commit_to_test_if_git_could_not() {
        let mut app = commits_panel(6);
        app.update(Message::Core(Event::Bisected {
            op: mark("c5", "good"),
            result: Err("Your local changes would be overwritten".into()),
        }));
        key(&mut app, "<esc>");
        let state = BisectState::Testing {
            commit: "c2".into(),
            checked_out: false,
        };
        refreshed(&mut app, Some(bisect(state, &[])));
        key(&mut app, "b");
        assert_eq!(labels_shown(&app)[0], "Check out current commit (c2)");
        let checkout = Change::Branch(BranchOp::Checkout(CheckoutOp::Checkout("c2".into())));
        assert!(key(&mut app, "c").contains(&Effect::Core(Command::Change(checkout))));
    }

    #[test]
    fn waits_for_the_last_step_before_offering_the_next() {
        let mut app = commits_panel(6);
        refreshed(&mut app, Some(testing("c2")));
        let running = Change::Bisect(mark("c2", "bad"));
        app.update(queue_changed(vec![running], vec![]));
        assert_eq!(key(&mut app, "b"), []);
        assert_eq!(app.popups.shown(), None);
        assert!(app.notice.is_some());
    }

    #[test]
    fn resets_from_escape_once_confirmed() {
        let mut app = commits_panel(6);
        refreshed(&mut app, Some(bisect(BisectState::Stuck, &[])));
        for pressed in ["b", "<esc>"] {
            key(&mut app, pressed);
            assert_eq!(confirm_title(&app), Some("Reset 'git bisect'"), "{pressed}");
            if pressed == "b" {
                key(&mut app, "<esc>");
            }
        }
        assert_eq!(key(&mut app, "<enter>"), sent(BisectOp::Reset));
    }
}

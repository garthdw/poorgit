//! Comparing any two commits, branches or tags, as lazygit's diffing mode.

use poorgit_core::{Command, DiffRange, Source};
use poorgit_git::{Upstream, short_hash};

use super::{App, CommitFiles, Effect, View};
use crate::popup::{Chosen, Prompted};

/// What the selected commit, branch or tag is compared with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Comparison {
    /// What to call it.
    label: String,
    /// What git finds it by. A branch can move, so its commit is looked up at each refresh.
    revision: String,
    /// Its hash, once that is known.
    commit: Option<String>,
    /// Whether the changes are those from what is selected to it, rather than from it.
    reversed: bool,
}

impl Comparison {
    /// With what the user typed.
    pub(super) fn with(revision: &str) -> Self {
        Self::called(revision, revision)
    }

    fn called(label: &str, revision: &str) -> Self {
        Self {
            label: label.to_owned(),
            revision: revision.to_owned(),
            commit: None,
            reversed: false,
        }
    }

    pub(super) fn find_commit(&self) -> Effect {
        Effect::Core(Command::FindCommit(self.revision.clone()))
    }

    /// Whether another commit may come to be called what it is called.
    pub(super) fn can_move(&self) -> bool {
        self.commit.as_ref() != Some(&self.revision)
    }

    /// What the footer says.
    pub fn status(&self) -> String {
        if self.reversed {
            format!("Comparing the selection to {}", self.label)
        } else {
            format!("Comparing {} to the selection", self.label)
        }
    }
}

/// The changes from one commit to another, of any two.
pub(super) fn between(from: Option<String>, to: String) -> Source {
    Source::CommitRange {
        first: from.clone().unwrap_or_default(),
        parent: from,
        last: to,
    }
}

impl CommitFiles {
    /// What its commit is, or was last amended to.
    pub fn newest_hash(&self) -> &String {
        self.becomes.as_ref().unwrap_or(&self.hash)
    }

    /// What the diffs of its files are of.
    pub(super) fn source(&self) -> Source {
        if self.compared {
            between(self.parent.clone(), self.hash.clone())
        } else {
            Source::CommitFile {
                hash: self.hash.clone(),
                parent: self.parent.clone(),
            }
        }
    }
}

impl App {
    /// The two commits compared, where something that is one is selected.
    pub(super) fn compared_range(&self) -> Option<DiffRange> {
        let comparison = self.comparison.as_ref()?;
        let with = comparison.commit.clone()?;
        let selected = match self.view(self.panels.focused()) {
            View::LocalBranches => &self.panels.branches().selected()?.hash,
            View::RemoteBranches => &(self.panels.remote_branches()?.branches.selected())?.hash,
            View::Tags => &self.panels.tags().selected()?.hash,
            view => self.selected_hash(view)?,
        };
        let selected = Some(selected.to_owned()).filter(|hash| !hash.is_empty())?;
        Some(if comparison.reversed {
            (Some(selected), with)
        } else {
            (Some(with), selected)
        })
    }

    /// lazygit's `DiffingMenuAction`.
    pub(super) fn open_compare_menu(&mut self) {
        let mut offered = Vec::new();
        if let Some((revision, name)) = self.selected_ref() {
            offered.push(Comparison::called(&name, &revision));
            let upstream = (self.panels.branches().selected())
                .filter(|_| self.view(self.panels.focused()) == View::LocalBranches)
                .and_then(|branch| branch.upstream.as_ref())
                .filter(|upstream| upstream.is_stored());
            offered.extend(upstream.map(|upstream: &Upstream| {
                Comparison::called(upstream.name(), &upstream.reference)
            }));
        } else if let Some(hash) = self.selected_or_shown_hash() {
            offered.push(Comparison::called(short_hash(hash), hash));
        }
        let mut items: Vec<(String, Option<char>, Chosen)> = offered
            .into_iter()
            .map(|comparison| {
                let label = format!("Diff {}", comparison.label);
                (label, None, Chosen::CompareWith(Some(comparison)))
            })
            .collect();
        items.push((
            "Enter ref to diff".into(),
            None,
            Chosen::Prompt {
                title: "Enter ref:".into(),
                then: Prompted::CompareWith,
            },
        ));
        if let Some(comparison) = &self.comparison {
            let reversed = Comparison {
                reversed: !comparison.reversed,
                ..comparison.clone()
            };
            items.push((
                "Reverse diff direction".into(),
                None,
                Chosen::CompareWith(Some(reversed)),
            ));
            items.push(("Exit diff mode".into(), None, Chosen::CompareWith(None)));
        }
        self.open_menu("Diffing", items);
    }

    /// The hash of the commit selected, or of the one whose files are shown.
    fn selected_or_shown_hash(&self) -> Option<&str> {
        match self.view(self.panels.focused()) {
            View::CommitFiles => Some(&self.panels.commit_files()?.hash),
            view => self.selected_hash(view),
        }
    }

    /// Compares what is selected as `comparison` says, once its commit is known, or no longer
    /// compares it.
    pub(super) fn compare_with(&mut self, comparison: Option<Comparison>) -> Vec<Effect> {
        match comparison {
            Some(comparison) if comparison.commit.is_none() => {
                let find = comparison.find_commit();
                self.asked_comparison = Some(comparison);
                vec![find]
            }
            comparison => {
                self.asked_comparison = None;
                self.comparison = comparison;
                // They are the files of what was compared, or not compared, until now.
                self.panels.close_commit_files();
                self.show_selected_diff()
            }
        }
    }

    /// The commit that `name` names is known, or that there is none.
    pub(super) fn commit_named(
        &mut self,
        name: &str,
        result: Result<String, String>,
    ) -> Vec<Effect> {
        let asked = (self.asked_comparison).take_if(|asked| asked.revision == name);
        let current = (self.comparison.as_ref()).filter(|current| current.revision == name);
        let Some(comparison) = asked.or_else(|| current.cloned()) else {
            return vec![];
        };
        match result {
            Ok(commit) if comparison.commit.as_ref() == Some(&commit) => vec![],
            Ok(commit) => self.compare_with(Some(Comparison {
                commit: Some(commit),
                ..comparison
            })),
            Err(error) => {
                let ended = comparison.commit.is_some();
                self.notice = Some(error);
                if ended {
                    self.compare_with(None)
                } else {
                    vec![]
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use poorgit_core::Event;
    use poorgit_git::Head;
    use pretty_assertions::assert_eq;

    use super::super::tests::{
        app_with, app_with_branches, branch, changes, commits_panel, empty_snapshot, file,
        files_read, key, labels_shown, menu_labels, pending_request, tracking,
    };
    use super::super::{Message, Mode};
    use super::*;
    use crate::layout::Panel;

    fn named(app: &mut App, name: &str, commit: Result<&str, &str>) -> Vec<Effect> {
        app.update(Message::Core(Event::CommitNamed {
            name: name.into(),
            result: commit.map(str::to_owned).map_err(str::to_owned),
        }))
    }

    fn find(name: &str) -> Vec<Effect> {
        vec![Effect::Core(Command::FindCommit(name.into()))]
    }

    /// Picks the item called `label` of the menu that `W` opens.
    fn pick(app: &mut App, label: &str) -> Vec<Effect> {
        key(app, "W");
        let labels = labels_shown(app);
        let index = labels.iter().position(|it| it == label);
        for _ in 0..index.unwrap_or_else(|| panic!("no {label} in {labels:?}")) {
            key(app, "<down>");
        }
        key(app, "<enter>")
    }

    fn compared(app: &App) -> Option<DiffRange> {
        pending_request(app).source.range()
    }

    fn range(from: &str, to: &str) -> Option<DiffRange> {
        Some((Some(from.into()), to.into()))
    }

    #[test]
    fn compares_a_commit_with_whatever_is_selected_next() {
        let mut app = commits_panel(4);
        key(&mut app, "j");
        assert_eq!(pick(&mut app, "Diff c1"), find("c1"));
        assert_eq!(app.mode(), None, "its commit isn't known yet");
        named(&mut app, "c1", Ok("c1"));
        assert_eq!(app.mode(), Some(Mode::Comparing));

        key(&mut app, "j");
        assert_eq!(compared(&app), range("c1", "c2"));
        assert_eq!(
            app.comparison.as_ref().map(Comparison::status).as_deref(),
            Some("Comparing c1 to the selection")
        );
        pick(&mut app, "Reverse diff direction");
        assert_eq!(compared(&app), range("c2", "c1"));

        key(&mut app, "<esc>");
        assert_eq!(app.mode(), None);
        assert_eq!(pending_request(&app).source, Source::Commit("c2".into()));
    }

    #[test]
    fn follows_a_branch_that_moves_until_it_is_gone() {
        let mut app = app_with_branches();
        assert_eq!(pick(&mut app, "Diff main"), find("refs/heads/main"));
        named(&mut app, "refs/heads/main", Ok("before"));
        key(&mut app, "j");
        let feature = app.panels.branches().items[1].hash.clone();
        assert_eq!(compared(&app), range("before", &feature));

        let refreshed = |app: &mut App| {
            let branches = app.panels.branches().items.clone();
            app.update(Message::Core(Event::Refreshed(Ok(Box::new(
                poorgit_core::Snapshot {
                    branches,
                    ..empty_snapshot(vec![])
                },
            )))))
        };
        assert!(refreshed(&mut app).ends_with(&find("refs/heads/main")));
        assert_eq!(named(&mut app, "refs/heads/main", Ok("before")), []);
        named(&mut app, "refs/heads/main", Ok("after"));
        assert_eq!(compared(&app), range("after", &feature));

        named(&mut app, "refs/heads/main", Err("There is no commit"));
        assert_eq!(app.mode(), None);
        assert_eq!(app.notice.as_deref(), Some("There is no commit"));
    }

    #[test]
    fn offers_a_branchs_upstream_and_what_is_typed() {
        let mut app = app_with_branches();
        app.panels.branches_mut().items[0] = poorgit_git::Branch {
            upstream: tracking(0, 0),
            ..branch("main", true)
        };
        app.repository.set_head(Some(Head::Branch("main".into())));
        key(&mut app, "W");
        assert_eq!(
            labels_shown(&app),
            ["Diff main", "Diff fork/topic", "Enter ref to diff"]
        );
        key(&mut app, "<esc>");
        pick(&mut app, "Enter ref to diff");
        assert_eq!(key(&mut app, "<enter>"), []);
        pick(&mut app, "Enter ref to diff");
        app.update(Message::Paste("nope".into()));
        assert_eq!(key(&mut app, "<enter>"), find("nope"));
        named(&mut app, "nope", Err("There is no commit called 'nope'"));
        assert_eq!(app.mode(), None);
        assert!(app.notice.is_some());
    }

    #[test]
    fn opens_the_files_between_the_two() {
        let mut app = commits_panel(4);
        pick(&mut app, "Diff c0");
        named(&mut app, "c0", Ok("c0"));
        key(&mut app, "j");
        assert_eq!(
            key(&mut app, "<enter>"),
            [Effect::Core(Command::LoadCommitFiles {
                id: 1,
                hash: "c1".into(),
                since: Some("c0".into()),
            })]
        );
        files_read(&mut app, "c1", Ok(changes("c0", vec![file(b"M ", "file")])));
        let request = pending_request(&app);
        assert_eq!(request.path, "file");
        assert_eq!(request.source, between(Some("c0".into()), "c1".into()));
        assert_eq!(key(&mut app, "<space>"), []);
        assert_eq!(app.patch, None, "it isn't one commit's");
        assert!(app.notice.is_some());

        key(&mut app, "<esc>");
        assert_eq!(app.mode(), Some(Mode::Comparing), "only the files close");
        assert_eq!(compared(&app), range("c0", "c1"));
    }

    #[test]
    fn leaves_the_files_panel_to_the_working_tree() {
        let (mut app, _) = app_with(vec![file(b" M", "changed")]);
        app.comparison = Some(Comparison {
            commit: Some("c0".into()),
            ..Comparison::with("c0")
        });
        assert_eq!(app.panels.focused(), Panel::Files);
        assert_eq!(app.compared_range(), None);
        key(&mut app, "W");
        assert_eq!(
            menu_labels(&app).len(),
            3,
            "nothing selected to compare with"
        );
    }
}

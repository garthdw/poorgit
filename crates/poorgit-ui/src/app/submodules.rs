//! Adding, updating and removing submodules, as lazygit's `SubmodulesController`.

use poorgit_core::{Change, DiscardOp, SubmoduleOp, choices};

use super::keys::ViewKey;
use super::{Action, App, CopyAction, Effect};
use crate::popup::{Chosen, Prompted};
use crate::task::Task;

/// What a key does with submodules.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubmoduleAction {
    Enter,
    New,
    Update,
    Init,
    EditUrl,
    Remove,
    BulkOptions,
}

impl SubmoduleAction {
    pub(super) fn description(self) -> &'static str {
        match self {
            SubmoduleAction::Enter => "Enter",
            SubmoduleAction::New => "New submodule",
            SubmoduleAction::Update => "Update",
            SubmoduleAction::Init => "Initialise",
            SubmoduleAction::EditUrl => "Update submodule URL",
            SubmoduleAction::Remove => "Remove",
            SubmoduleAction::BulkOptions => "View bulk submodule options",
        }
    }
}

impl App {
    pub(super) fn act_on_submodule(&mut self, action: SubmoduleAction) -> Vec<Effect> {
        match action {
            SubmoduleAction::Enter => return self.enter_submodule(),
            SubmoduleAction::New => self.ask("New submodule URL:", "", Prompted::NewSubmoduleUrl),
            SubmoduleAction::Update => return self.change_submodule(SubmoduleOp::Update),
            SubmoduleAction::Init => {
                return self.change_submodule(|name| SubmoduleOp::Init(Some(name)));
            }
            SubmoduleAction::EditUrl => self.edit_submodule_url(),
            SubmoduleAction::Remove => return self.remove_submodule(),
            SubmoduleAction::BulkOptions => self.open_bulk_submodule_menu(),
        }
        vec![]
    }

    pub(super) fn submodules_keys(&self) -> Vec<ViewKey<'_>> {
        let universal = &self.config.keybinding.universal;
        let keys = &self.config.keybinding.submodules;
        vec![
            (
                &universal.go_into,
                Action::Submodule(SubmoduleAction::Enter),
                Some("Enter"),
            ),
            (
                &universal.select,
                Action::Submodule(SubmoduleAction::Enter),
                None,
            ),
            (
                &universal.remove,
                Action::Submodule(SubmoduleAction::Remove),
                Some("Remove"),
            ),
            (
                &keys.update,
                Action::Submodule(SubmoduleAction::Update),
                Some("Update"),
            ),
            (
                &universal.new,
                Action::Submodule(SubmoduleAction::New),
                Some("New submodule"),
            ),
            (
                &universal.edit,
                Action::Submodule(SubmoduleAction::EditUrl),
                None,
            ),
            (&keys.init, Action::Submodule(SubmoduleAction::Init), None),
            (
                &keys.bulk_menu,
                Action::Submodule(SubmoduleAction::BulkOptions),
                None,
            ),
            (
                &universal.copy_to_clipboard,
                Action::Copy(CopyAction::Selected),
                None,
            ),
        ]
    }

    /// Asks for the name of a submodule cloned from `url`.
    pub(super) fn ask_for_submodule_name(&mut self, url: String) {
        let name = choices::clone_name(&url).to_owned();
        self.ask(
            "New submodule name:",
            name,
            Prompted::NewSubmoduleName { url },
        );
    }

    pub(super) fn edit_submodule_url(&mut self) {
        if let Some(submodule) = self.panels.submodules().selected() {
            let (name, url) = (submodule.name.clone(), submodule.url.clone());
            let title = format!("Update URL for submodule '{name}'");
            self.ask(title, url, Prompted::SubmoduleUrl { name });
        }
    }

    pub(super) fn change_submodule(&mut self, op: impl Fn(String) -> SubmoduleOp) -> Vec<Effect> {
        match self.panels.submodules().selected() {
            Some(submodule) => {
                let op = op(submodule.name.clone());
                self.send_change(Change::Submodule(op))
            }
            None => vec![],
        }
    }

    pub(super) fn remove_submodule(&mut self) -> Vec<Effect> {
        match self.panels.submodules().selected() {
            Some(submodule) => {
                let remove = DiscardOp::RemoveSubmodule(submodule.name.clone());
                self.discard(remove, Vec::new())
            }
            None => vec![],
        }
    }

    pub(super) fn open_bulk_submodule_menu(&mut self) {
        let change = |op| Chosen::Do(Task::Submodule(op));
        self.open_menu(
            "Bulk submodule options",
            [
                (
                    "Initialise all submodules",
                    Some('i'),
                    change(SubmoduleOp::Init(None)),
                ),
                (
                    "Update initialised submodules",
                    Some('u'),
                    change(SubmoduleOp::UpdateAll { recursively: false }),
                ),
                (
                    "Initialise and update all submodules recursively",
                    Some('r'),
                    change(SubmoduleOp::UpdateAll { recursively: true }),
                ),
                (
                    "Deinitialise all submodules",
                    Some('d'),
                    Chosen::Discard(DiscardOp::DeinitSubmodules),
                ),
            ],
        );
    }

    pub(super) fn submodule_changed(&mut self, op: SubmoduleOp, result: Result<(), String>) {
        self.stop_status(Some(super::changes::submodule_status(&op)));
        if let Err(error) = result {
            self.alert(error);
        }
    }
}

#[cfg(test)]
mod tests {
    use poorgit_core::{Command, Event};
    use poorgit_git::DiscardLoss;
    use pretty_assertions::assert_eq;

    use super::super::tests::{app_with_worktrees, key, type_text};
    use super::*;
    use crate::app::{Message, View};
    use crate::layout::Panel;
    use crate::popup::Popup;

    fn sent(change: Change) -> Vec<Effect> {
        vec![Effect::Core(Command::Change(change))]
    }

    fn app_with_submodules() -> App {
        let mut app = app_with_worktrees();
        key(&mut app, "]");
        assert_eq!(app.view(Panel::Files), View::Submodules);
        app
    }

    #[test]
    fn adds_a_submodule_where_the_prompts_say() {
        let mut app = app_with_submodules();
        key(&mut app, "n");
        type_text(&mut app, "https://example.com/tool.git");
        key(&mut app, "<enter>");
        key(&mut app, "<enter>");
        type_text(&mut app, "s");
        let add = SubmoduleOp::Add {
            name: "tool".into(),
            path: "tools".into(),
            url: "https://example.com/tool.git".into(),
        };
        assert_eq!(
            key(&mut app, "<enter>"),
            sent(Change::Submodule(add.clone()))
        );
        assert!(app.statuses.waiting());
        app.update(Message::Core(Event::SubmoduleDone {
            op: add,
            result: Err("no such repository".into()),
        }));
        assert!(!app.statuses.waiting());
        assert!(
            matches!(app.popups.shown(), Some(Popup::Alert { message, .. })
            if message == "no such repository")
        );
    }

    #[test]
    fn adds_no_submodule_without_a_url_name_or_path() {
        let mut app = app_with_submodules();
        key(&mut app, "n");
        assert_eq!(key(&mut app, "<enter>"), []);
        assert_eq!(app.popups.shown(), None);
    }

    #[test]
    fn changes_the_selected_submodule() {
        let mut app = app_with_submodules();
        let name = || "lib".to_owned();
        for (keys, op) in [
            (&["u"][..], SubmoduleOp::Update(name())),
            (&["i"], SubmoduleOp::Init(Some(name()))),
            (
                &["e", "<enter>"],
                SubmoduleOp::SetUrl {
                    name: name(),
                    url: "https://example.com/lib.git".into(),
                },
            ),
            (&["b", "i"], SubmoduleOp::Init(None)),
            (&["b", "u"], SubmoduleOp::UpdateAll { recursively: false }),
            (&["b", "r"], SubmoduleOp::UpdateAll { recursively: true }),
        ] {
            let effects = keys
                .iter()
                .fold(vec![], |_, pressed| key(&mut app, pressed));
            assert_eq!(effects, sent(Change::Submodule(op)), "{keys:?}");
        }
    }

    #[test]
    fn asks_before_losing_a_submodule() {
        for (keys, op) in [
            (&["d"][..], DiscardOp::RemoveSubmodule("lib".into())),
            (&["b", "d"], DiscardOp::DeinitSubmodules),
        ] {
            let mut app = app_with_submodules();
            let effects = keys
                .iter()
                .fold(vec![], |_, pressed| key(&mut app, pressed));
            let discard = |accepted| Change::Discard {
                op: op.clone(),
                accepted,
            };
            assert_eq!(effects, sent(discard(vec![])));
            let losses = vec![DiscardLoss::Changes("lib".into())];
            app.update(Message::Core(Event::Discarded {
                op: op.clone(),
                result: Err(poorgit_core::LossFailure::Losing(losses.clone())),
            }));
            assert_eq!(key(&mut app, "<enter>"), sent(discard(losses)));
        }
    }

    #[test]
    fn enters_no_submodule_that_is_not_checked_out() {
        let mut app = app_with_submodules();
        app.panels.submodules_mut().items[0].checked_out = false;
        assert_eq!(key(&mut app, "<enter>"), []);
        assert_eq!(
            app.notice.as_deref(),
            Some("lib isn't checked out. Update it first")
        );
    }
}

//! Popups: opening them, their keys, and what they go on to do.

use poorgit_config::add_shell_command;
use poorgit_core::choices::{self, WorktreeBranch};
use poorgit_core::{
    AgentCommand, AmendContent, BisectOp, BranchOp, Change, Checkout, CheckoutOp, Command,
    CommitOp, CommitPlacement, DiscardOp, PatchOp, RebaseOp, RemoteOp, ReviewCommand, SentChange,
    StashOp, SubmoduleOp, SyncOp, TagOp, UndoDirection, merging, wording,
};
use poorgit_git::command_log::Logged;
use poorgit_git::{
    AuthorChange, BisectTerms, Credential, LogFilter, NewUpstream, OperationStep, PushTarget,
    RecentRepository, short_ref_name,
};
use poorgit_hosting::pull_request::{Merge, ReviewChange, ReviewRequest, Verdict};

use super::branching::new_branch_prompt;
use super::committing::{split_message, without_merge_prompt};
use super::panes::{ELSEWHERE, agent_item};
use super::reviewing::merge_question;
use super::{App, Comparison, DELETING, Effect, FilesTab, Focus, SENDING_COMMENT, TerminalUser};
use crate::keybindings::{Key, KeyCode};
use crate::layout::{self, Panel};
use crate::list::List;
use crate::popup::{
    Chosen, CommitMessage, Confirmed, Menu, MenuItem, Popup, Prompted, Purpose, Written, menu_list,
};
use crate::popups::Waiting;
use crate::search::SearchPrompt;
use crate::status;
use crate::task::{Going, Leaving, OpenOn, Opening, Task};
use crate::text_input::TextInput;
use crate::widgets::message_box::MessageBox;
use crate::widgets::{Outcome, text_field};

impl App {
    /// Answers the questions whose popups have closed: the one that was being `answered` with the
    /// change among `effects`, if there is one, and any other by doing without. Each must be, as the
    /// changes waiting are held until then.
    pub(super) fn answer_questions(&mut self, effects: &mut Vec<Effect>, answered: Option<u64>) {
        for question in self.popups.take_closed() {
            let position = effects.iter().position(|effect| {
                answered == Some(question) && matches!(effect, Effect::Core(Command::Change(_)))
            });
            let index = position.unwrap_or(effects.len());
            let change = match position.map(|index| effects.remove(index)) {
                Some(Effect::Core(Command::Change(change))) => Some(change),
                _ => None,
            };
            effects.insert(index, Effect::Core(Command::Answer { question, change }));
        }
    }

    pub(super) fn paste(&mut self, text: &str) -> Vec<Effect> {
        let line = text.trim_matches(['\r', '\n']);
        let line = line.replace("\r\n", " ").replace(['\r', '\n', '\t'], " ");
        let mut effects = Vec::new();
        if matches!(self.popups.shown(), Some(Popup::Menu(menu)) if menu.filters_as_typed)
            && self.prompt.is_none()
        {
            effects = self.start_search();
        }
        if let Some(prompt) = &mut self.prompt {
            prompt.input.insert(&line);
            effects.extend(self.filter_as_typed());
            return effects;
        }
        match self.popups.shown_mut() {
            Some(Popup::CommitMessage(popup)) => popup.paste(text),
            Some(Popup::TextBox(text_box)) => text_box.input.insert(text),
            Some(Popup::Prompt { input, .. } | Popup::Credential { input, .. }) => {
                input.insert(&line);
            }
            _ => {}
        }
        vec![]
    }

    /// Leaves the repository, asking first if that would drop changes that wait.
    pub(super) fn leave(&mut self, leaving: Leaving) -> Vec<Effect> {
        let waiting = &self.unfinished.waiting;
        if !waiting.is_empty() {
            let title = match leaving {
                Leaving::Quit(_) => "Quit",
                Leaving::Open(_) => "Leave repository",
            };
            self.open(Popup::confirm(
                title,
                leaving_prompt(waiting),
                Confirmed::Leave(leaving),
            ));
            return vec![];
        }
        match leaving {
            Leaving::Quit(end_in) => {
                self.quit = Some(end_in);
                vec![]
            }
            Leaving::Open(opening) => vec![Effect::OpenRepo {
                opening,
                drop_waiting: false,
            }],
        }
    }

    pub(super) fn open_recent_repositories_menu(&mut self, repositories: Vec<RecentRepository>) {
        if repositories.is_empty() {
            self.notice = Some("You haven't opened another repository yet".into());
            return;
        }
        let items = repositories
            .into_iter()
            .map(|repository| MenuItem {
                // What a filter looks through. `view` draws it in columns.
                label: poorgit_platform::with_tilde(&repository.path),
                keys: Vec::new(),
                then: Chosen::OpenRepository(repository),
                section: None,
            })
            .collect();
        self.open(Popup::Menu(Menu {
            filters_as_typed: true,
            ..Menu::new("Recent repositories", items)
        }));
    }

    /// Acts on the text typed into a prompt.
    fn prompted(&mut self, text: &str, then: Prompted) -> Vec<Effect> {
        match then {
            Prompted::CompareWith
            | Prompted::FilterByPath
            | Prompted::FilterByAuthor
            | Prompted::OldBisectTerm
            | Prompted::NewBisectTerm { .. }
            | Prompted::ShellCommand
            | Prompted::PushTag { .. }
            | Prompted::NewSubmoduleUrl
            | Prompted::NewSubmoduleName { .. }
            | Prompted::NewSubmodulePath { .. }
            | Prompted::SubmoduleUrl { .. }
                if text.trim().is_empty() =>
            {
                vec![]
            }
            Prompted::CompareWith => self.compare_with(Some(Comparison::with(text.trim()))),
            Prompted::FilterByPath => self.filter_log(Some(LogFilter::Path(text.trim().into()))),
            Prompted::FilterByAuthor => {
                self.filter_log(Some(LogFilter::Author(text.trim().into())))
            }
            Prompted::OldBisectTerm => {
                self.ask_for_new_bisect_term(text.trim().to_owned());
                vec![]
            }
            Prompted::NewBisectTerm { old } => {
                let new = text.trim().to_owned();
                let start = BisectOp::StartWithTerms(BisectTerms { old, new });
                self.send_change(Change::Bisect(start))
            }
            Prompted::ShellCommand => {
                add_shell_command(&mut self.shell_commands, text);
                self.command_log.action("Shell command");
                self.command_log.log(Logged::Command(text.to_owned()));
                vec![Effect::GiveTerminal(TerminalUser::Shell(text.to_owned()))]
            }
            Prompted::NewBranch { base } => self.checkout(CheckoutOp::Create {
                name: choices::branch_name(text),
                base,
            }),
            Prompted::MoveCommits { base } => self.start_rebase(RebaseOp::MoveCommits {
                name: choices::branch_name(text),
                base,
            }),
            Prompted::CheckoutByName => {
                let name = text.trim();
                let op = match name.split_once('/') {
                    Some((remote, branch)) if self.remote(remote).is_some() => {
                        let branch = NewUpstream {
                            remote: remote.into(),
                            branch: branch.into(),
                        };
                        choices::checkout_remote(&self.branches.items, branch)
                    }
                    _ => CheckoutOp::Checkout(name.into()),
                };
                self.checkout(op)
            }
            Prompted::Author { co_author, hashes } => {
                let author = text.trim().to_owned();
                let attribute = if co_author {
                    AuthorChange::AddCoAuthor(author)
                } else {
                    AuthorChange::Set(author)
                };
                self.start_rebase(RebaseOp::AmendAttribute { hashes, attribute })
            }
            Prompted::CoAuthor => {
                if let Some(Popup::CommitMessage(popup)) = self.popups.shown_mut() {
                    popup.add_co_author(text.trim());
                }
                vec![]
            }
            Prompted::RenameBranch { from } => self.send_change(Change::Branch(BranchOp::Rename {
                from,
                to: choices::branch_name(text),
            })),
            Prompted::PushUpstream { branch } => match choices::typed_upstream(text) {
                Some(upstream) => self.sync(SyncOp::Push {
                    branch,
                    lease: None,
                    target: PushTarget::New(upstream),
                }),
                None => self.invalid_upstream(),
            },
            Prompted::SetUpstream { branch } => match choices::typed_upstream(text) {
                Some(upstream) => {
                    self.send_change(Change::Branch(BranchOp::SetUpstream { branch, upstream }))
                }
                None => self.invalid_upstream(),
            },
            Prompted::PushTag { tag } => {
                let remote = text.trim().to_owned();
                self.sync(SyncOp::PushTag { remote, tag })
            }
            Prompted::NewWorktreeBranch => {
                let branches = &self.branches.items;
                let branch = match WorktreeBranch::typed(text, branches, &self.remotes.items) {
                    Ok(branch) => branch,
                    Err(refused) => return self.refuse(refused),
                };
                let title = match &branch {
                    WorktreeBranch::Local(branch) => format!("Worktree for branch '{branch}':"),
                    WorktreeBranch::Tracking { branch, upstream } => {
                        format!("New branch '{branch}' tracking '{upstream}':")
                    }
                    WorktreeBranch::New { branch, base } => {
                        format!("New branch '{branch}' from '{}':", short_ref_name(base))
                    }
                };
                let path = branch.suggested_path(&self.worktrees.items);
                self.ask(title, path, Prompted::NewWorktreePath(branch));
                vec![]
            }
            Prompted::NewWorktreePath(branch) => {
                self.send_change(branch.add_at(text.trim().to_owned()))
            }
            Prompted::Stash(kind) => self.change_stash(StashOp::Push {
                kind,
                message: text.to_owned(),
            }),
            Prompted::NewSubmoduleUrl => {
                self.ask_for_submodule_name(text.trim().to_owned());
                vec![]
            }
            Prompted::NewSubmoduleName { url } => {
                let name = text.trim().to_owned();
                let path = name.clone();
                self.ask(
                    "New submodule path:",
                    path,
                    Prompted::NewSubmodulePath { url, name },
                );
                vec![]
            }
            Prompted::NewSubmodulePath { url, name } => {
                let path = text.trim().to_owned();
                self.send_change(Change::Submodule(SubmoduleOp::Add { name, path, url }))
            }
            Prompted::SubmoduleUrl { name } => {
                let url = text.trim().to_owned();
                self.send_change(Change::Submodule(SubmoduleOp::SetUrl { name, url }))
            }
            Prompted::NewRemoteName => {
                self.ask(
                    "New remote url:",
                    "",
                    Prompted::NewRemoteUrl {
                        name: text.trim().to_owned(),
                    },
                );
                vec![]
            }
            Prompted::NewRemoteUrl { name } => self.send_change(Change::Remote(RemoteOp::Add {
                name,
                url: text.trim().to_owned(),
            })),
            Prompted::EditRemoteName { name } => {
                let url = self
                    .remote(&name)
                    .map(|remote| remote.url.clone())
                    .unwrap_or_default();
                self.ask(
                    format!("Enter updated remote url for {name}:"),
                    url,
                    Prompted::EditRemoteUrl {
                        name,
                        new_name: text.trim().to_owned(),
                    },
                );
                vec![]
            }
            Prompted::EditRemoteUrl { name, new_name } => {
                self.send_change(Change::Remote(RemoteOp::Edit {
                    name,
                    new_name,
                    url: text.trim().to_owned(),
                }))
            }
            Prompted::RenameStash { hash } => self.change_stash(StashOp::Rename {
                hash,
                message: text.to_owned(),
            }),
            Prompted::PullUpstream { branch } => match choices::typed_upstream(text) {
                Some(upstream) => self.sync(SyncOp::Pull {
                    branch,
                    upstream: Some(upstream),
                    reconcile: None,
                }),
                None => self.invalid_upstream(),
            },
        }
    }

    /// Asks for a yes before `then`, in place of any popup open.
    pub(super) fn confirm(
        &mut self,
        title: impl Into<String>,
        prompt: impl Into<String>,
        then: Confirmed,
    ) {
        self.popups.show(Popup::confirm(title, prompt, then));
    }

    /// Asks for a line of text, starting as `initial`, in place of any popup open.
    pub(super) fn ask(
        &mut self,
        title: impl Into<String>,
        initial: impl Into<String>,
        then: Prompted,
    ) {
        self.popups
            .show(Popup::prompt(title, &initial.into(), then));
    }

    /// Opens `popup`, once the one in use, if any, is closed.
    pub(super) fn open(&mut self, popup: Popup) {
        if self.in_use() {
            self.popups.wait(Waiting::Popup(Box::new(popup)));
        } else {
            let question = self.popups.take_unasked();
            self.show(popup, question);
            self.popup_arrived = self.popups.shown().is_some();
        }
    }

    /// Whether a popup or the search prompt is open, which others wait for.
    pub(super) fn in_use(&self) -> bool {
        self.popups.shown().is_some() || self.prompt.is_some()
    }

    /// Shows `popup` to ask `question`, unless it is too late for it.
    fn show(&mut self, popup: Popup, question: Option<u64>) {
        match self.too_late_for(&popup) {
            Some(why) => self.notice = Some(why.into()),
            None => self.popups.show_asking(popup, question),
        }
    }

    /// Opens the menu that `plan` worked out, or says why it couldn't.
    pub(super) fn planned<T>(
        &mut self,
        plan: Command,
        worked_out: Result<T, String>,
        open: impl FnOnce(&mut Self, T),
    ) {
        if !self.may_open_planned(Effect::Core(plan)) {
            return;
        }
        match worked_out {
            Ok(worked_out) => open(self, worked_out),
            Err(error) => self.alert(error),
        }
    }

    /// Whether the menu that `plan` worked out can open now. Otherwise it is worked out again once
    /// the popup in use is closed, if that isn't the same menu.
    fn may_open_planned(&mut self, plan: Effect) -> bool {
        if !self.in_use() {
            self.planned = Some(plan);
            return true;
        }
        if self.planned.as_ref() != Some(&plan) {
            self.popups.wait(Waiting::Plan(Box::new(plan)));
        }
        false
    }

    /// Opens what waits for the popup in use to close, the first first.
    pub(super) fn open_waiting(&mut self) -> Vec<Effect> {
        let mut effects = Vec::new();
        while !self.in_use()
            && let Some((waiting, question)) = self.popups.next_waiting()
        {
            match waiting {
                Waiting::Popup(popup) => self.show(*popup, question),
                Waiting::Losing { popup, head } if head == self.head => {
                    self.popups.show_asking(*popup, question);
                }
                Waiting::Losing { popup, .. } => {
                    self.notice = Some(
                        "Nothing was discarded, as something else has been checked out since"
                            .into(),
                    );
                    if let Popup::Confirm {
                        then: Confirmed::LosingRebase { op, .. },
                        ..
                    } = *popup
                    {
                        self.reopen_message(op);
                    }
                }
                Waiting::Plan(effect) => effects.push(*effect),
            }
        }
        effects
    }

    /// Brings back the message typed for `op`, if any, which wasn't done.
    pub(super) fn reopen_message(&mut self, op: RebaseOp) {
        let (purpose, summary, description) = match op {
            RebaseOp::Reword {
                hash,
                summary,
                description,
            } => (Purpose::Reword { hash }, summary, description),
            RebaseOp::RewordInEditor {
                hash,
                message: Some(message),
            } => {
                let (summary, description) = split_message(&message);
                let purpose = Purpose::Reword { hash };
                (purpose, summary.to_owned(), description.to_owned())
            }
            RebaseOp::CreateAmend {
                hash,
                summary,
                description,
                content,
            } => {
                let with_changes = content == AmendContent::WithChanges;
                let purpose = Purpose::AmendCommit { hash, with_changes };
                (purpose, summary, description)
            }
            RebaseOp::Patch {
                op:
                    PatchOp::NewCommit {
                        placement,
                        summary,
                        description,
                    },
                ..
            } => {
                let before = placement == CommitPlacement::Before;
                (Purpose::PatchCommit { before }, summary, description)
            }
            _ => return,
        };
        self.open(Popup::CommitMessage(CommitMessage {
            initial: Default::default(),
            ..CommitMessage::new(&summary, &description, purpose)
        }));
    }

    /// Whether the popup that just opened answers the last key pressed.
    pub(super) fn is_expected(&self) -> bool {
        self.asked_for_popup
            && matches!(
                self.popups.shown(),
                Some(
                    Popup::Menu(_)
                        | Popup::CommitMessage(_)
                        | Popup::TextBox(_)
                        | Popup::Threads(_)
                        | Popup::Consumers(_)
                        | Popup::Credential { .. }
                )
            )
    }

    /// Says what went wrong.
    pub(super) fn alert(&mut self, message: String) {
        self.open(Popup::Alert {
            title: "Error".into(),
            message,
            offset: 0,
        });
    }

    pub(super) fn open_menu(
        &mut self,
        title: impl Into<String>,
        items: impl IntoIterator<Item = (impl Into<String>, Option<char>, Chosen)>,
    ) {
        self.open_items_menu(title, menu_items(items));
    }

    pub(super) fn open_items_menu(&mut self, title: impl Into<String>, items: Vec<MenuItem>) {
        self.open(Popup::Menu(Menu::new(title, items)));
    }

    /// Asks before `then` loses what it does.
    pub(super) fn confirm_losing(&mut self, then: Confirmed) {
        let popup = losing_popup(then);
        if self.in_use() {
            let head = self.head.clone();
            let popup = Box::new(popup);
            self.popups.wait(Waiting::Losing { popup, head });
        } else {
            self.open(popup);
        }
    }

    pub(super) fn popup_key(&mut self, key: &Key) -> Vec<Effect> {
        if !self.popups.is_read() {
            return vec![];
        }
        if matches!(self.popups.shown(), Some(Popup::Menu(menu)) if menu.filters_as_typed)
            && key.types_text()
            && !self.drives_filtered_menu(key)
        {
            let mut effects = self.start_search();
            effects.extend(self.prompt_key(key));
            return effects;
        }
        let body = self.body_area();
        let keys = &self.config.keybinding.universal;
        match self.popups.shown_mut() {
            Some(Popup::Consumers(_)) => self.consumers_key(key),
            Some(Popup::Confirm {
                title,
                prompt,
                offset,
                then,
            }) => {
                let outcome = MessageBox::new(title, prompt)
                    .with_rows_above(then.rows_above(prompt, body))
                    .key(keys, key, body, offset);
                let title = title.clone();
                let then = then.clone();
                match outcome {
                    Outcome::Confirmed => {
                        self.popups.close();
                        self.confirmed(then)
                    }
                    Outcome::Closed => {
                        self.popups.close();
                        if let Confirmed::LosingRebase { op, .. } = then {
                            self.reopen_message(op);
                        }
                        vec![]
                    }
                    Outcome::Stays => {
                        if keys.edit.contains(key)
                            && let Some((pull_request, merge, message)) = then.merge_with_message()
                        {
                            let written = Written::Merge {
                                pull_request: pull_request.clone(),
                                merge: merge.clone(),
                            };
                            self.popups.close();
                            self.write_from(title, &merging::message_text(message), written);
                        }
                        vec![]
                    }
                }
            }
            Some(Popup::Alert {
                title,
                message,
                offset,
            }) => {
                match MessageBox::new(title, message).key(keys, key, body, offset) {
                    Outcome::Confirmed | Outcome::Closed => {
                        self.popups.close();
                    }
                    Outcome::Stays => {}
                }
                vec![]
            }
            Some(Popup::CommitMessage(_)) => self.commit_message_key(key),
            Some(Popup::TextBox(_)) => self.text_box_key(key),
            Some(Popup::Threads(_)) => self.threads_key(key),
            Some(Popup::Menu(_)) => self.menu_key(key),
            Some(Popup::Credential { input, .. }) => {
                // As lazygit, closing the popup answers with nothing rather than stopping git.
                let answer = match text_field::key(input, key, &keys.confirm, &keys.return_) {
                    Outcome::Confirmed => input.text().to_owned(),
                    Outcome::Closed => String::new(),
                    Outcome::Stays => return vec![],
                };
                self.popups.close();
                vec![Effect::Core(Command::AnswerCredential(answer))]
            }
            Some(Popup::Prompt {
                input,
                recalled,
                then,
                ..
            }) => {
                let older = keys.prev_item.contains(key);
                if (older || keys.next_item.contains(key)) && !key.types_text() {
                    if *then == Prompted::ShellCommand {
                        recalled.step(older, self.shell_commands.iter(), input);
                    }
                    return vec![];
                }
                match text_field::key(input, key, &keys.confirm, &keys.return_) {
                    Outcome::Confirmed => {
                        let (text, then) = (input.text().to_owned(), then.clone());
                        self.popups.close();
                        self.prompted(&text, then)
                    }
                    Outcome::Closed => {
                        self.popups.close();
                        vec![]
                    }
                    Outcome::Stays => vec![],
                }
            }
            None => vec![],
        }
    }

    /// Does what was asked about, now that the answer is yes.
    pub(super) fn confirmed(&mut self, then: Confirmed) -> Vec<Effect> {
        match then {
            Confirmed::Do(task) => self.carry_out(task),
            Confirmed::StageAllThen(commit) => self.stage_all_then(commit),
            Confirmed::StopFiltering => self.stop_filtering(),
            Confirmed::DeleteBranches(deletion) => self.delete(deletion),
            Confirmed::Checkout(checkout) => {
                self.show_local_branches_and_send(Change::Checkout(checkout))
            }
            Confirmed::NameBranchToMoveTo(branch) => {
                self.ask(
                    new_branch_prompt(&branch),
                    "",
                    Prompted::MoveCommits { base: None },
                );
                vec![]
            }
            Confirmed::DeleteComment { pull_request, id } => {
                self.statuses.start(DELETING);
                vec![Effect::Core(Command::Review(
                    ReviewCommand::DeleteComment { pull_request, id },
                ))]
            }
            Confirmed::SendReview(request) => self.send_review(*request),
            Confirmed::ReplaceMessage(message) => {
                self.replace_message(&message);
                vec![]
            }
            Confirmed::SelectFixupBase { hash, stage_all } => {
                self.select_fixup_base(&hash, stage_all)
            }
            Confirmed::IgnoreTracked { path, ignore_in } => self.send_change(Change::Ignore {
                path,
                untrack: true,
                ignore_in,
            }),
            Confirmed::DeleteTag(name) => self.send_change(Change::Tag(TagOp::Delete(name))),
            Confirmed::Undo { step, redo, head } => {
                let direction = if redo {
                    UndoDirection::Redo
                } else {
                    UndoDirection::Undo
                };
                self.send_change(Change::Undo {
                    step,
                    direction,
                    head,
                })
            }
            Confirmed::RemoveRemote(name) => {
                self.send_change(Change::Remote(RemoteOp::Remove(name)))
            }
            Confirmed::Leave(Leaving::Quit(end_in)) => {
                self.quit = Some(end_in);
                vec![Effect::Core(Command::DropWaiting)]
            }
            Confirmed::Leave(Leaving::Open(opening)) => vec![Effect::OpenRepo {
                opening,
                drop_waiting: true,
            }],
            Confirmed::SwitchWorktree(path) => self.leave(Leaving::Open(Opening {
                path,
                going: Going::Across,
                open_on: Some(OpenOn::LocalBranches),
            })),
            Confirmed::Stash { op, accepted } => self.change_stash_losing(op, accepted),
            Confirmed::ContinueAfterConflicts(stop) => {
                vec![Effect::Core(Command::FindUnstaged(stop))]
            }
            Confirmed::StageAndContinue { stop, stage } => {
                self.start_rebase(RebaseOp::StageAndContinue { stop, stage })
            }
            Confirmed::Discard { op, accepted } => self.discard(op, accepted),
            Confirmed::LosingRebase { op, accepted, head } => {
                self.start_losing_rebase(op, accepted, head)
            }
            Confirmed::DiscardPatch(toggle) => {
                self.patch = None;
                self.toggle_patch(toggle)
            }
            Confirmed::Patch(action) => self.patch_action(action, true),
        }
    }

    fn carry_out(&mut self, task: Task) -> Vec<Effect> {
        match task {
            Task::Commit(commit) => self.commit(commit),
            Task::Rebase(op) => self.start_rebase(op),
            Task::Branch(BranchOp::Delete(deletion)) => self.delete(deletion),
            Task::Branch(BranchOp::Checkout(op)) => self.checkout(op),
            Task::Branch(op) => self.send_change(Change::Branch(op)),
            Task::Sync(op) => self.sync(op),
            Task::Bisect(op) => self.send_change(Change::Bisect(op)),
            Task::Submodule(op) => self.send_change(Change::Submodule(op)),
        }
    }

    /// Does what the menu item picked does.
    fn chosen(&mut self, chosen: Chosen) -> Vec<Effect> {
        match chosen {
            Chosen::Act(action) => self.act(action),
            Chosen::Do(task) => self.carry_out(task),
            Chosen::EditMessage { hash, then } => vec![self.load_message(hash, then)],
            Chosen::Refused(why) => self.refuse(why),
            Chosen::CompareWith(comparison) => self.compare_with(comparison),
            Chosen::FilterLog(filter) => self.filter_log(filter),
            Chosen::ResetBisect => {
                self.confirm_bisect_reset();
                vec![]
            }
            Chosen::OpenRepository(repository) => self.leave(Leaving::Open(Opening {
                path: repository.path,
                going: Going::Elsewhere,
                open_on: None,
            })),
            Chosen::Copy { text, what } => vec![Effect::Copy {
                text,
                what: what.into(),
            }],
            Chosen::CopyFullPath(path) => vec![self.copy_full_path(path)],
            Chosen::ReadToCopy(text) => vec![Effect::Core(Command::ReadText(text))],
            Chosen::Message(action) => self.act_on_message(action),
            Chosen::SetLog(log) => self.set_log(log),
            Chosen::GraphOptions => {
                self.open_graph_menu();
                vec![]
            }
            Chosen::LogOrderOptions => {
                self.open_log_order_menu();
                vec![]
            }
            Chosen::Ignore { path, ignore_in } => self.ignore(path, ignore_in),
            Chosen::FilterFiles(filter) => self.change_tree(|tree| tree.set_status_filter(filter)),
            Chosen::CancelChange { id, name } => self.cancel_change(id, &name),
            Chosen::MergeFile(path, strategy) => {
                let mut effects = self.leave_main();
                effects.extend(self.send_change(Change::MergeFile { path, strategy }));
                effects
            }
            Chosen::ResolveConflict { path, resolution } => {
                self.send_change(Change::ResolveConflict { path, resolution })
            }
            Chosen::SendComment { agent, comment } => {
                self.statuses.start(SENDING_COMMENT);
                vec![Effect::Core(Command::Agent(AgentCommand::SendComment {
                    agent,
                    comment,
                }))]
            }
            Chosen::CopyComment(comment) => {
                self.forget_draft(&comment);
                vec![Effect::Copy {
                    text: comment.message(),
                    what: "Comment".into(),
                }]
            }
            Chosen::AgentsElsewhere { agents, comment } => {
                let items = agents
                    .into_iter()
                    .map(|agent| agent_item(agent, ELSEWHERE, comment.clone()))
                    .collect();
                self.open_items_menu("Send comment to", items);
                vec![]
            }
            Chosen::MergeTool => self.send_change(Change::Commit(CommitOp::MergeTool)),
            Chosen::ViewCommits(of) => vec![self.open_commits(of)],
            Chosen::DeleteBranches(upstreams) => self.delete_branches(upstreams),
            Chosen::DeleteRemoteBranches(branches) => {
                self.confirm_remote_deletion(branches);
                vec![]
            }
            Chosen::SetUpstream(branch) => {
                self.ask_for_upstream(&branch.clone(), Prompted::SetUpstream { branch });
                vec![]
            }
            Chosen::CreatePullRequest { from, into } => self.create_pull_request(&from, &into),
            Chosen::SetBaseRemote(remote) => self.send_change(Change::SetBaseRemote(remote)),
            Chosen::DeleteComment {
                pull_request,
                comment,
            } => {
                self.confirm_deleting_comment(pull_request, comment);
                vec![]
            }
            Chosen::SubmitReview(pull_request, verdict) => {
                let number = pull_request.summary.number;
                let title = match verdict {
                    Verdict::Comment => format!("Review #{number} with a summary (optional)"),
                    Verdict::Approve => format!("Approve #{number} with a summary (optional)"),
                    Verdict::RequestChanges => format!("Request changes to #{number}"),
                };
                self.write(
                    title,
                    Written::Review {
                        pull_request,
                        verdict,
                    },
                );
                vec![]
            }
            Chosen::MergePullRequest(pull_request, merge) => {
                self.ask_to_merge(pull_request, merge);
                vec![]
            }
            Chosen::ChangeBase(pull_request, base) => self.send_review(ReviewRequest {
                pull_request,
                change: ReviewChange::ChangeBase(base),
            }),
            Chosen::ShowChanges { id, since } => self.show_changes(&id, since),
            Chosen::PickPullRequestRemote { from } => self.pick_pull_request_remote(from),
            Chosen::PickPullRequestBranch { from, remote } => {
                self.pick_pull_request_branch(from, &remote)
            }
            Chosen::ResetTo { name, reference } => {
                self.open_reset_menu(&name, &reference);
                vec![]
            }
            Chosen::RebaseOnto { name, reference } => vec![Effect::Core(Command::PlanRebase {
                branch: reference,
                name,
            })],
            Chosen::Discard(op) => self.discard(op, Vec::new()),
            Chosen::Prompt { title, then } => {
                self.ask(title, "", then);
                vec![]
            }
            Chosen::Step(operation, OperationStep::Continue) => {
                let (Some(merge), Some(stop)) = (&self.aborted_merge, self.stop.clone()) else {
                    return self.start_rebase(RebaseOp::Step(operation, OperationStep::Continue));
                };
                self.confirm(
                    "Continue",
                    without_merge_prompt(merge),
                    Confirmed::StageAndContinue {
                        stop,
                        stage: Vec::new(),
                    },
                );
                vec![]
            }
            Chosen::Step(operation, OperationStep::Abort) => self.abort(operation, false),
            Chosen::Step(operation, step) => self.start_rebase(RebaseOp::Step(operation, step)),
            Chosen::Patch(action) => self.patch_action(action, false),
            // As lazygit's extras menu, whose toggle also leaves the log it hides.
            Chosen::ToggleCommandLog => {
                let shown = !self.command_log.shown();
                self.command_log.set_shown(shown);
                if !shown {
                    self.leave_command_log();
                }
                vec![Effect::RememberCommandLog { hidden: !shown }]
            }
            Chosen::FocusCommandLog => {
                self.command_log.set_shown(true);
                let left_main = self.release_main();
                self.focus = Focus::CommandLog;
                if left_main {
                    self.show_selected_diff()
                } else {
                    vec![]
                }
            }
            Chosen::ViewConflicts => {
                self.files_tab = FilesTab::Files;
                self.focus_side_panel(Panel::Files)
            }
        }
    }

    /// A key while a menu is open: picking an item, moving through them, or closing it.
    pub(super) fn menu_key(&mut self, key: &Key) -> Vec<Effect> {
        let body = self.body_area();
        let keys = &self.config.keybinding.universal;
        let Some(Popup::Menu(menu)) = self.popups.shown_mut() else {
            return vec![];
        };
        let by_key = menu
            .items
            .items
            .iter()
            .filter(|_| !menu.filters_as_typed)
            .find(|item| item.keys.contains(key));
        let page = layout::popup_rows(body).saturating_sub(menu.filter_rows().into());
        let chosen = if let Some(item) = by_key {
            Some(item.then.clone())
        } else if keys.confirm.contains(key) {
            menu.items.selected().map(|item| item.then.clone())
        } else {
            let list = menu_list(&menu.rows(body));
            let selected = list
                .row(menu.items.list.selected)
                .and_then(|row| list.index(list.key(keys, key, row, page)?));
            if let Some(selected) = selected {
                menu.items.list.selected = selected;
            } else if keys.scroll_left.contains(key) {
                menu.left = menu.left.saturating_sub(layout::popup_text_width(body) / 3);
            } else if keys.scroll_right.contains(key) {
                menu.left += layout::popup_text_width(body) / 3;
            } else if keys.start_search.contains(key) {
                return self.start_search();
            } else if keys.return_.contains(key) {
                if menu.items.filter().is_some() {
                    menu.items.set_filter(None);
                } else {
                    self.popups.close();
                }
            }
            None
        };
        match chosen {
            Some(chosen) => {
                self.popups.close();
                self.chosen(chosen)
            }
            None => vec![],
        }
    }

    /// The prompt of the filter row under the open menu, if it filters as it is typed and the
    /// filtering has started.
    pub fn menu_filter(&self) -> Option<&SearchPrompt> {
        self.prompt.as_ref().filter(
            |_| matches!(self.popups.shown(), Some(Popup::Menu(menu)) if menu.filters_as_typed),
        )
    }

    /// Whether `key` moves through or picks from a menu that filters as it is typed, rather than
    /// being typed into its filter. As in the fork, the menu's own keys drive it until the
    /// filtering starts, and then only those that type nothing.
    pub(super) fn drives_filtered_menu(&self, key: &Key) -> bool {
        let keys = &self.config.keybinding.universal;
        matches!(self.popups.shown(), Some(Popup::Menu(menu)) if menu.filters_as_typed)
            && (self.prompt.is_none() || !key.types_text())
            && [
                &keys.confirm,
                &keys.prev_item,
                &keys.next_item,
                &keys.prev_page,
                &keys.next_page,
                &keys.goto_top,
                &keys.goto_bottom,
                &keys.scroll_left,
                &keys.scroll_right,
            ]
            .iter()
            .any(|binding| binding.contains(key))
    }

    /// A key while a box to type text in is open: typing, sending it, or closing it with the text
    /// kept for next time. A reply then goes back to the comments it is to, and a merge to the
    /// question that shows the message suggested.
    fn text_box_key(&mut self, key: &Key) -> Vec<Effect> {
        let keys = &self.config.keybinding.universal;
        let Some(Popup::TextBox(text_box)) = self.popups.shown_mut() else {
            return vec![];
        };
        if text_box.offers_agent && self.config.keybinding.main.send_to_agent.contains(key) {
            return match self.popups.close() {
                Some(Popup::TextBox(text_box)) => self.give_to_agent(text_box),
                _ => vec![],
            };
        }
        let sends = match text_field::key(
            &mut text_box.input,
            key,
            &keys.confirm_in_editor,
            &keys.return_,
        ) {
            Outcome::Confirmed => true,
            Outcome::Closed => false,
            Outcome::Stays => return vec![],
        };
        let Some(Popup::TextBox(text_box)) = self.popups.close() else {
            return vec![];
        };
        let is_empty = text_box.input.text().trim().is_empty();
        if !sends {
            if let Written::Reply(reader) = &text_box.then
                && self.review_page().is_none()
            {
                self.popups.show(Popup::Threads(reader.clone()));
            }
            if let Written::Merge {
                pull_request,
                merge,
            } = &text_box.then
            {
                let title = text_box.title.clone();
                self.popups
                    .show(merge_question(title, pull_request.clone(), merge.clone()));
            }
            if !is_empty {
                self.unsent = Some(text_box);
            }
            return vec![];
        }
        if let Some(refused) = text_box.then.refuses_empty().filter(|_| is_empty) {
            self.popups.show(Popup::TextBox(text_box));
            return self.refuse(refused);
        }
        let text = text_box.input.text().trim().to_owned();
        let (pull_request, change) = match &text_box.then {
            Written::AgentComment(_) => return self.give_to_agent(text_box),
            Written::ReviewComment {
                pull_request,
                place,
                ..
            } => {
                let place = place.clone();
                (pull_request, ReviewChange::Comment { place, body: text })
            }
            Written::Reply(reader) => {
                let Some(thread) = reader.thread() else {
                    return self.refuse("There is no comment to reply to");
                };
                self.main.go_back(reader.before);
                let thread = thread.id.clone();
                (
                    &reader.pull_request,
                    ReviewChange::Reply { thread, body: text },
                )
            }
            Written::Review {
                pull_request,
                verdict,
            } => (
                pull_request,
                ReviewChange::Submit {
                    verdict: *verdict,
                    summary: text,
                },
            ),
            Written::Merge {
                pull_request,
                merge,
            } => {
                let merge = Merge {
                    message: Some(merging::written_message(&text)),
                    ..merge.clone()
                };
                (pull_request, ReviewChange::Merge(merge))
            }
        };
        let request = ReviewRequest {
            pull_request: pull_request.clone(),
            change,
        };
        self.sending_reviews.push((request.clone(), text_box));
        self.send_review(request)
    }

    /// A key while the commit message popup is open: typing, switching between the summary
    /// and the description, committing, or closing it with the message kept for next time.
    fn commit_message_key(&mut self, key: &Key) -> Vec<Effect> {
        if (self.config.keybinding.commit_message.commit_menu).contains(key) {
            self.open_commit_message_menu();
            return vec![];
        }
        let Some(Popup::CommitMessage(popup)) = self.popups.shown_mut() else {
            return vec![];
        };
        let keys = &self.config.keybinding.universal;
        let confirm = keys.confirm_in_editor.contains(key)
            || (!popup.in_description && keys.confirm.contains(key));
        if keys.return_.contains(key) {
            let is_commit = matches!(popup.purpose, Purpose::Commit { .. });
            if is_commit && popup.message() != popup.initial {
                self.preserved_message = popup.message();
            }
            self.popups.close();
        } else if keys.toggle_panel.contains(key) {
            popup.in_description = !popup.in_description;
        } else if let (true, Purpose::Tag { at }) = (confirm, &popup.purpose) {
            let (name, message) = popup.message();
            if name.trim().is_empty() {
                return self.refuse("A tag needs a name");
            }
            let op = TagOp::Create {
                name: name.trim().to_owned(),
                at: at.clone(),
                message,
            };
            self.popups.close();
            return self.send_change(Change::Tag(op));
        } else if confirm {
            if popup.summary.text().trim().is_empty() {
                return self.refuse("You cannot commit without a commit message");
            }
            let skip_hooks = popup.skips_hooks(&self.config.git.skip_hook_prefix);
            let (summary, description) = popup.message();
            let op = match popup.purpose.clone() {
                Purpose::Reword { hash } => RebaseOp::Reword {
                    hash,
                    summary,
                    description,
                },
                Purpose::AmendCommit { hash, with_changes } => RebaseOp::CreateAmend {
                    hash,
                    summary,
                    description,
                    content: if with_changes {
                        AmendContent::WithChanges
                    } else {
                        AmendContent::MessageOnly
                    },
                },
                Purpose::PatchCommit { before } => {
                    let Some(patch) = self.patch.clone() else {
                        return self.refuse("There is no patch any more");
                    };
                    RebaseOp::Patch {
                        patch,
                        op: PatchOp::NewCommit {
                            placement: if before {
                                CommitPlacement::Before
                            } else {
                                CommitPlacement::After
                            },
                            summary,
                            description,
                        },
                    }
                }
                Purpose::Commit { .. } | Purpose::Tag { .. } => {
                    self.popups.close();
                    // Kept until the commit succeeds, so that a failing hook doesn't lose it.
                    self.preserved_message = (summary.clone(), description.clone());
                    return self.send_change(Change::Commit(CommitOp::Commit {
                        summary,
                        description,
                        skip_hooks,
                    }));
                }
            };
            self.popups.close();
            return self.start_rebase(op);
        } else {
            popup.focused_mut().key(key);
        }
        vec![]
    }

    pub(super) fn open_command_log_menu(&mut self) {
        self.open_menu(
            "Command log",
            [
                (
                    "Toggle show/hide command log",
                    Some('t'),
                    Chosen::ToggleCommandLog,
                ),
                ("Focus command log", Some('f'), Chosen::FocusCommandLog),
            ],
        );
    }

    pub(super) fn credential_requested(&mut self, credential: Credential) -> Vec<Effect> {
        let popup = Popup::Credential {
            credential,
            input: TextInput::new("", false),
        };
        if !self.in_use() {
            self.open(popup);
            return vec![];
        }
        // Before anything else, as git waits for the answer.
        self.popups.wait_first(popup);
        let toast = "git needs credentials, asked for once this is closed".into();
        vec![self.toast(toast, status::Kind::Toast)]
    }
}

/// Asks before `then` loses what it does, as lazygit's `confirmDiscardingNestedRepositories`.
fn losing_popup(then: Confirmed) -> Popup {
    let (title, loses) = match &then {
        Confirmed::Discard {
            op: DiscardOp::Checkout { .. },
            ..
        } => (
            "Checkout file",
            "Checking this out also discards the following.",
        ),
        Confirmed::Discard {
            op: DiscardOp::Lines { .. },
            ..
        } => ("Discard lines", "This discards the following for good."),
        Confirmed::Discard {
            op: op @ DiscardOp::Reset(_),
            ..
        } => (op.action(), "This discards the following for good."),
        Confirmed::Discard {
            op: op @ DiscardOp::RemoveSubmodule(_),
            ..
        } => (
            op.action(),
            "Removing this submodule deletes the following for good.",
        ),
        Confirmed::Discard {
            op: DiscardOp::DeinitSubmodules,
            ..
        } => (
            "Deinitialise all submodules",
            "This discards the following for good.",
        ),
        Confirmed::LosingRebase {
            op:
                op @ (RebaseOp::Merge { .. }
                | RebaseOp::SquashMerge { .. }
                | RebaseOp::CherryPick(_)
                | RebaseOp::MoveCommits { .. }
                | RebaseOp::Revert(_)),
            ..
        } => (op.action(), "This discards the following for good."),
        Confirmed::LosingRebase {
            op:
                op @ (RebaseOp::Step(..)
                | RebaseOp::StageAndContinue { .. }
                | RebaseOp::DiscardAndAbort { .. }),
            ..
        } => (op.action(), "This discards the following for good."),
        Confirmed::LosingRebase { op, .. } if !matches!(op, RebaseOp::DiscardFromCommit { .. }) => {
            (op.action(), "Rebasing discards the following for good.")
        }
        Confirmed::Stash { op, .. } => (op.action(), "This discards the following for good."),
        Confirmed::Checkout(Checkout {
            op: CheckoutOp::ForceCheckout(_),
            ..
        }) => (
            "Force checkout branch",
            "This discards the following for good.",
        ),
        Confirmed::Checkout(_) => (
            "Checkout branch",
            "Checking this out discards the following for good.",
        ),
        Confirmed::DeleteBranches(_) => (
            "Remove worktree",
            "Removing the worktrees discards the following for good.",
        ),
        _ => (
            "Discard changes",
            "Discarding this also discards the following.",
        ),
    };
    let lost = wording::list_losses(then.losses());
    Popup::confirm(title, format!("{loses} Are you sure?\n\n{lost}"), then)
}

/// Asks whether to leave while the changes of `waiting` are queued.
pub(super) fn leaving_prompt(waiting: &[SentChange]) -> String {
    if waiting.is_empty() {
        return "Nothing is queued any more. Do you still want to leave?".into();
    }
    let waiting: Vec<_> = (waiting.iter())
        .map(|sent| format!("- {}", sent.change.name()))
        .collect();
    format!(
        "These changes are queued, and won't be made if you leave now. What is already running \
         will finish. Are you sure?\n\n{}",
        wording::first_of(&waiting, "\n")
    )
}

/// The items of a menu, each given as its label, the key that picks it and what it does.
pub(super) fn menu_items(
    items: impl IntoIterator<Item = (impl Into<String>, Option<char>, Chosen)>,
) -> Vec<MenuItem> {
    let items = items.into_iter().map(|(label, key, then)| MenuItem {
        label: label.into(),
        keys: key
            .map(|char| Key::new(KeyCode::Char(char)))
            .into_iter()
            .collect(),
        then,
        section: None,
    });
    items.collect()
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;
    use poorgit_core::{
        BranchFailure, Cancelled, CommitsOf, DiffRequest, Event, LeftWorktrees, RebaseFailure,
        Source, SyncFailure,
    };
    use poorgit_git::{Credential, DiscardLoss, Head, Operation};

    use crate::app::tests::{
        alert_message, answer, app_with, app_with_branches, asked, branch_not_found, commit_render,
        commits_panel, confirm_title, conflicts, consumers_app, consumers_popup, deleting, file,
        find_consumers, key, key_at_once, menu_title, merging_app, message_read,
        pick_upstream_option, rebase_effect, rebase_planned, refresh_during, screen, shown_status,
        stopped_at, tracking, type_text,
    };
    use crate::app::{COMMITTING, CONFLICTS, Copied, Message};
    use crate::pane::PaneId;
    use crate::status::Item;
    use crate::task::MessageFor;

    #[test]
    fn declines_a_question_whose_popup_closes_without_an_answer() {
        let mut app = app_with_branches();
        app.update(branch_not_found());
        app.update(Message::PopupRead(1));
        assert_eq!(key(&mut app, "<esc>"), [answer(None)]);

        let diverged = asked(Event::Synced {
            op: SyncOp::Pull {
                branch: "main".into(),
                upstream: None,
                reconcile: None,
            },
            result: Err(SyncFailure::Diverged),
        });
        app.update(diverged);
        app.update(Message::PopupRead(2));
        assert_eq!(
            key(&mut app, "j"),
            [],
            "a menu still asks with another item"
        );
        assert_eq!(key(&mut app, "<esc>"), [answer(None)]);
    }

    #[test]
    fn goes_on_asking_a_question_as_its_popup_changes() {
        let mut app = app_with_branches();
        app.update(branch_not_found());
        let Some(Popup::Confirm { prompt, .. }) = app.popups.shown_mut() else {
            panic!("{:?}", app.popups.shown());
        };
        prompt.push_str(" Its remote has changed.");
        assert_eq!(app.update(Message::PopupRead(1)), [], "still asked");
        assert_eq!(key(&mut app, "<esc>"), [answer(None)]);
    }

    fn checkout() -> Confirmed {
        Confirmed::Do(Task::Branch(BranchOp::Checkout(CheckoutOp::Checkout(
            "hash".into(),
        ))))
    }

    #[test]
    fn asks_a_question_with_a_popup_shown_at_once() {
        let mut app = app_with_branches();
        app.popups.ask(7);
        app.confirm("Undo", "Undo?", checkout());
        assert_eq!(app.update(Message::PopupRead(1)), [], "still asked");
        assert!(matches!(
            &key(&mut app, "<enter>")[..],
            [Effect::Core(Command::Answer {
                question: 7,
                change: Some(Change::Branch(_))
            })]
        ));
    }

    #[test]
    fn declines_a_question_given_up_on_as_another_popup_is_confirmed() {
        let mut app = app_with_branches();
        app.confirm("Undo", "Undo?", checkout());
        app.update(asked(Event::StashDone {
            op: StashOp::Apply("hash".into()),
            result: Err(poorgit_core::LossFailure::Losing(vec![
                DiscardLoss::Ignored(vec!["ignored".into()]),
            ])),
        }));
        app.head = Some(Head::Branch("other".into()));
        assert_eq!(
            key(&mut app, "<enter>"),
            [
                Effect::Core(Command::Change(Change::Branch(BranchOp::Checkout(
                    CheckoutOp::Checkout("hash".into())
                )))),
                answer(None),
            ]
        );
    }

    #[test]
    fn asks_a_question_once_the_popup_in_use_is_closed() {
        let mut app = app_with_branches();
        app.alert("something else".into());
        let losing = Event::StashDone {
            op: StashOp::Apply("hash".into()),
            result: Err(poorgit_core::LossFailure::Losing(vec![
                DiscardLoss::Ignored(vec!["ignored".into()]),
            ])),
        };
        assert_eq!(app.update(asked(losing)), [Effect::GiveTimeToRead(1)]);
        app.update(Message::PopupRead(1));
        assert_eq!(key(&mut app, "<esc>"), [Effect::GiveTimeToRead(2)]);
        app.update(Message::PopupRead(2));
        assert!(matches!(
            &key(&mut app, "<enter>")[..],
            [Effect::Core(Command::Answer {
                question: 7,
                change: Some(Change::Stash { .. })
            })]
        ));
    }

    #[test]
    fn declines_a_question_that_it_does_not_ask() {
        let mut app = app_with_branches();
        let gone = asked(Event::Synced {
            op: SyncOp::Push {
                branch: "gone".into(),
                lease: None,
                target: PushTarget::New(NewUpstream {
                    remote: "origin".into(),
                    branch: "gone".into(),
                }),
            },
            result: Err(SyncFailure::Diverged),
        });
        assert_eq!(app.update(gone), [answer(None)]);
    }

    #[test]
    fn lets_go_of_what_is_cancelled_and_says_so_after_why() {
        let mut app = app_with_branches();
        app.statuses.start(COMMITTING);
        app.sync(SyncOp::Fetch);
        app.start_on(DELETING, vec![Item::Tag("v1".into())]);
        app.alert("the checkout failed".into());
        app.update(Message::Core(Event::Cancelled(Cancelled {
            after: "Checkout branch topic".into(),
            reason: poorgit_core::CancelReason::AfterFailure,
            changes: vec![
                Change::Commit(CommitOp::Commit {
                    summary: "one".into(),
                    description: String::new(),
                    skip_hooks: false,
                }),
                Change::Sync(SyncOp::Fetch),
                Change::Tag(TagOp::Delete("v1".into())),
            ],
        })));
        assert!(!app.statuses.waiting());
        assert_eq!(alert_message(&app), Some("the checkout failed"));
        key(&mut app, "<esc>");
        assert_eq!(
            alert_message(&app),
            Some(
                "'Checkout branch topic' didn't succeed. What was queued after it and depends on it \
                 was cancelled:\n\n- Commit \"one\"\n- Fetch\n- Delete local tag v1"
            )
        );
        assert_eq!(app.sync(SyncOp::Fetch).len(), 1, "another may start");
    }

    #[test]
    fn shows_a_range_of_commits_as_one_diff() {
        let mut app = commits_panel(4);
        key(&mut app, "j");
        key(&mut app, "v");
        let range = |effects: &[Effect]| {
            effects.iter().find_map(|effect| match effect {
                Effect::Render {
                    pane: PaneId::Main,
                    request: DiffRequest { source, .. },
                    ..
                } => Some(source.clone()),
                _ => None,
            })
        };
        assert_eq!(
            range(&key(&mut app, "j")),
            Some(Source::CommitRange {
                first: "c2".into(),
                parent: Some("c3".into()),
                last: "c1".into(),
            })
        );
        assert_eq!(
            range(&key(&mut app, "<s-up>")),
            Some(Source::Commit("c1".into())),
            "a range of one is one commit"
        );
        key(&mut app, "<s-up>");
        assert_eq!(
            commit_render(&key(&mut app, "<esc>")).as_deref(),
            Some("c0"),
            "one commit once the range ends"
        );
    }

    #[test]
    fn keeps_what_is_typed_when_something_else_wants_to_open() {
        let mut app = app_with_branches();
        key(&mut app, "n");
        type_text(&mut app, "topic");
        let opened = app.popups.shown().cloned();
        let credential = Credential::Password;
        app.update(Message::Core(Event::BranchDone {
            op: deleting(&["feature"], false, LeftWorktrees::None),
            result: Err(BranchFailure::NotMerged),
        }));
        app.update(Message::Core(Event::Rebased {
            op: RebaseOp::Step(Operation::Merge, OperationStep::Continue),
            result: conflicts(Operation::Merge),
        }));
        app.asked_messages.ask(MessageFor::Reword);
        message_read(&mut app, "gone", "message");
        app.update(Message::Core(Event::CredentialRequested(credential)));
        assert_eq!(app.popups.shown(), opened.as_ref());

        key(&mut app, "<esc>");
        assert!(matches!(app.popups.shown(), Some(Popup::Credential { .. })));
        key(&mut app, "<esc>");
        assert_eq!(confirm_title(&app), Some("Force delete branch"));
        key(&mut app, "<esc>");
        assert!(matches!(app.popups.shown(), Some(Popup::Menu(menu)) if menu.title == CONFLICTS));
        key(&mut app, "<esc>");
        assert_eq!(app.popups.shown(), None);
        assert_eq!(app.notice.as_deref(), Some("The commit has changed since"));
    }

    #[test]
    fn offers_nothing_for_conflicts_resolved_while_it_waited() {
        let mut app = merging_app();
        refresh_during(&mut app, vec![file(b"UU", "a")], Some(Operation::Merge));
        key(&mut app, "c");
        app.update(Message::Core(Event::Rebased {
            op: RebaseOp::Step(Operation::Merge, OperationStep::Continue),
            result: conflicts(Operation::Merge),
        }));
        refresh_during(&mut app, vec![file(b"M ", "a")], Some(Operation::Merge));
        app.update(Message::Core(Event::ConflictsResolved(stopped_at(
            Operation::Merge,
        ))));
        key(&mut app, "<esc>");
        assert_eq!(confirm_title(&app), Some("Continue"));
        key(&mut app, "<esc>");
        assert_eq!(app.popups.shown(), None);
    }

    #[test]
    fn stays_in_the_repository_while_something_is_typed() {
        let added = || {
            Message::Core(Event::WorktreeAdded {
                path: "/wt".into(),
                result: Ok(()),
            })
        };
        let mut app = app_with_branches();
        assert!(matches!(app.update(added())[..], [Effect::OpenRepo { .. }]));
        key(&mut app, "n");
        let effects = app.update(added());
        assert!(
            matches!(effects[..], [Effect::ExpireStatus { .. }]),
            "{effects:?}"
        );
    }

    #[test]
    fn takes_no_key_meant_for_what_was_there_before_a_popup_opened() {
        let mut app = app_with_branches();
        app.update(Message::Core(Event::TagDone {
            op: TagOp::Delete("v1".into()),
            result: Err("failed".into()),
        }));
        let alert = app.popups.shown().cloned();
        assert!(matches!(alert, Some(Popup::Alert { .. })));
        for label in ["<esc>", "<enter>"] {
            key_at_once(&mut app, label);
            assert_eq!(app.popups.shown(), alert.as_ref());
        }
        app.update(Message::PopupRead(1));
        key_at_once(&mut app, "<esc>");
        assert_eq!(app.popups.shown(), None);

        key_at_once(&mut app, "n");
        app.update(Message::Core(Event::TagDone {
            op: TagOp::Delete("v1".into()),
            result: Err("failed".into()),
        }));
        for opened in [false, true] {
            assert_eq!(app.popups.shown() == alert.as_ref(), opened);
            key_at_once(&mut app, "<esc>");
        }
        assert_eq!(app.popups.shown(), alert.as_ref());
    }

    #[test]
    fn takes_keys_at_once_where_the_last_one_asked_for_the_popup() {
        let mut app = app_with_branches();
        key_at_once(&mut app, "r");
        assert_eq!(
            rebase_planned(&mut app, "refs/heads/feature", "feature", None),
            []
        );
        key_at_once(&mut app, "<esc>");
        assert_eq!(app.popups.shown(), None);

        key_at_once(&mut app, "r");
        key_at_once(&mut app, "j");
        assert_eq!(
            rebase_planned(&mut app, "refs/heads/feature", "feature", None),
            [Effect::GiveTimeToRead(1)]
        );
        key_at_once(&mut app, "<esc>");
        assert!(app.popups.shown().is_some());
    }

    #[test]
    fn says_what_failed_once_what_was_opened_since_is_closed() {
        let mut app = app_with_branches();
        key(&mut app, "n");
        type_text(&mut app, "topic");
        let opened = app.popups.shown().cloned();
        for error in ["first", "second"] {
            app.update(Message::Core(Event::TagDone {
                op: TagOp::Delete("v1".into()),
                result: Err(error.into()),
            }));
        }
        assert_eq!(app.popups.shown(), opened.as_ref());
        for error in ["first", "second"] {
            key(&mut app, "<esc>");
            assert!(
                matches!(app.popups.shown(), Some(Popup::Alert { message, .. }) if message == error)
            );
        }
        key(&mut app, "<esc>");
        assert_eq!(app.popups.shown(), None);
    }

    #[test]
    fn copies_commits_and_pastes_them_oldest_first() {
        let mut app = commits_panel(4);
        assert_eq!(key(&mut app, "V"), []);
        assert_eq!(app.notice.as_deref(), Some("No copied commits"));
        key(&mut app, "C");
        key(&mut app, "j");
        key(&mut app, "j");
        key(&mut app, "C");
        assert_eq!(app.copied.shown(), ["c0", "c2"]);
        key(&mut app, "v");
        key(&mut app, "k");
        key(&mut app, "C");
        assert_eq!(
            app.copied.shown(),
            ["c0", "c1", "c2"],
            "a range not all copied is copied"
        );
        key(&mut app, "C");
        assert_eq!(app.copied.shown(), ["c0"], "and uncopied once it is");
        key(&mut app, "<esc>");
        key(&mut app, "C");
        key(&mut app, "V");
        assert_eq!(confirm_title(&app), Some("Cherry-pick"));
        let paste = RebaseOp::CherryPick(vec!["c1".into(), "c0".into()]);
        assert_eq!(key(&mut app, "<enter>"), rebase_effect(paste.clone()));
        assert_eq!(shown_status(&app).as_deref(), Some("Cherry-picking"));
        app.update(Message::Core(Event::Rebased {
            op: paste.clone(),
            result: Ok(()),
        }));
        assert_eq!(
            app.copied.shown(),
            [] as [String; 0],
            "pasted, no longer marked"
        );
        key(&mut app, "V");
        assert_eq!(
            key(&mut app, "<enter>"),
            rebase_effect(paste.clone()),
            "but pasted again"
        );
        key(&mut app, "C");
        assert_eq!(
            app.copied.shown(),
            ["c1"],
            "a copy after a paste starts afresh"
        );
        app.update(Message::Core(Event::Rebased {
            op: paste,
            result: Err(RebaseFailure::NotPutBack("in the stash".into())),
        }));
        assert_eq!(app.copied.shown(), [] as [String; 0], "pasted all the same");
        assert!(
            matches!(app.popups.shown(), Some(Popup::Alert { message, .. }) if message == "in the stash")
        );
        key(&mut app, "<esc>");
        key(&mut app, "<c-r>");
        assert_eq!(app.copied, Copied::default());
    }

    #[test]
    fn offers_upstream_options_for_the_selected_branch() {
        let mut app = app_with_branches();
        app.branches.items[1].upstream = tracking(1, 0);
        key(&mut app, "j");
        assert_eq!(
            key(&mut app, "u"),
            [Effect::Core(Command::FindBaseBranch("feature".into()))]
        );
        let diverged_from = |from: &str| {
            Effect::Core(Command::LoadBranchCommits {
                of: CommitsOf {
                    reference: "refs/heads/feature".into(),
                    diverged_from: Some(from.into()),
                    filter: None,
                },
                limit: Some(300),
                reload: false,
            })
        };
        for (item, effect) in [
            ("<enter>", diverged_from("refs/remotes/fork/topic")),
            ("b", diverged_from("refs/remotes/origin/main")),
            (
                "u",
                Effect::Core(Command::Change(Change::Branch(BranchOp::UnsetUpstream(
                    "feature".into(),
                )))),
            ),
            (
                "r",
                Effect::Core(Command::PlanRebase {
                    branch: "refs/remotes/fork/topic".into(),
                    name: "fork/topic".into(),
                }),
            ),
        ] {
            assert_eq!(pick_upstream_option(&mut app, item), [effect], "{item}");
            assert_eq!(app.popups.shown(), None);
        }
        assert_eq!(pick_upstream_option(&mut app, "g"), []);
        assert_eq!(menu_title(&app), Some("Reset 'main' to fork/topic"));
        key(&mut app, "<esc>");
        assert_eq!(pick_upstream_option(&mut app, "s"), []);
        assert_eq!(
            key(&mut app, "<enter>"),
            [Effect::Core(Command::Change(Change::Branch(
                BranchOp::SetUpstream {
                    branch: "feature".into(),
                    upstream: NewUpstream {
                        remote: "origin".into(),
                        branch: "feature".into(),
                    },
                }
            )))]
        );
    }

    #[test]
    fn shows_what_is_under_way_until_it_finishes_and_toasts_for_a_while() {
        let (mut app, _) = app_with(vec![file(b"M ", "a")]);
        key(&mut app, "c");
        type_text(&mut app, "message");
        key(&mut app, "<enter>");
        assert_eq!(shown_status(&app).as_deref(), Some("Committing"));
        assert_eq!(app.notice, None, "the red notice is for errors");
        app.update(Message::Core(Event::Committed {
            op: CommitOp::Commit {
                summary: String::new(),
                description: String::new(),
                skip_hooks: false,
            },
            result: Ok(()),
        }));
        assert_eq!(shown_status(&app), None);
        let effects = key(&mut app, "|");
        let [Effect::ExpireStatus { id, .. }] = effects[..] else {
            panic!("expected the toast to expire, got {effects:?}");
        };
        assert_eq!(
            shown_status(&app).as_deref(),
            Some("No other diff renderers configured")
        );
        app.update(Message::StatusExpired(id));
        assert_eq!(shown_status(&app), None);
    }

    #[test]
    fn pages_through_a_menu_without_passing_over_rows() {
        let mut app = commits_panel(3);
        app.update(Message::Resize {
            width: 120,
            height: 16,
        });
        key(&mut app, "?");
        let selected = |app: &App| match app.popups.shown() {
            Some(Popup::Menu(menu)) => (menu.items.list.selected, menu.items.len()),
            _ => panic!("expected a menu"),
        };
        let shown = |app: &App| -> Vec<String> {
            let popup = layout::popup_text_area(layout::popup_of_rows(app.body_area(), 0));
            let (row, len) = selected(app);
            let footer = format!("{} of {len}", row + 1);
            screen(app)
                .iter()
                .map(|row| {
                    let columns = row.chars().skip(popup.x.into());
                    columns.take(popup.width.into()).collect::<String>()
                })
                .skip_while(|row| !row.contains("Keybindings"))
                .skip(1)
                .take_while(|row| !row.contains(&footer))
                .collect()
        };
        let mut pages = 0;
        loop {
            let before = selected(&app);
            let last = shown(&app).pop().unwrap_or_default();
            key(&mut app, ".");
            if selected(&app) == before {
                break;
            }
            pages += 1;
            assert!(shown(&app).contains(&last), "{last:?} is still shown");
        }
        assert!(pages > 1);
    }

    #[test]
    fn pages_to_the_top_of_consumers_whose_prompt_has_scrolled_away() {
        let mut app = consumers_app("consumers");
        key(&mut app, "0");
        let effects = key(&mut app, "i");
        find_consumers(&mut app, &effects);
        let Some(Popup::Consumers(popup)) = app.popups.shown_mut() else {
            panic!("expected the consumers popup");
        };
        let dependents = [r#"{"name": "legacy"}"#; 8].join(",");
        popup.report = serde_json::from_str(&format!(
            r#"{{"entity": {{"name": "early"}}, "basis": "textual", "complete": false,
                "incompleteReasons": [{{"detail": "matched by name"}}],
                "dependents": [{dependents}]}}"#
        ))
        .unwrap_or_else(|error| panic!("{error}"));
        app.update(Message::Resize {
            width: 80,
            height: 8,
        });
        key(&mut app, ">");
        key(&mut app, ",");
        assert_eq!(consumers_popup(&app).map(|popup| popup.selected), Some(4));
    }
}

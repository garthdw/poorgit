//! The popup in use, what waits for it to close, the questions they ask, and what was typed in
//! those before.

use std::collections::{HashMap, VecDeque};

use poorgit_config::add_shell_command;
use poorgit_core::merging;
use poorgit_git::Head;
use poorgit_hosting::pull_request::Thread;
use poorgit_search::Filter;
use ratatui::layout::Rect;

use crate::app::Effect;
use crate::keybindings::{Key, Keybindings, UniversalKeys};
use crate::list::{FilterOn, List, ListState};
use crate::popup::{
    Chosen, CommitMessage, Confirmed, Menu, MenuItem, Popup, Prompted, Purpose, TextBox,
    ThreadReader, Written, menu_list,
};
use crate::scrolling::Scroll;
use crate::search::{self, SearchPrompt, Searched};
use crate::widgets::message_box::MessageBox;
use crate::widgets::{Outcome, text_field};
use crate::{consumers, layout, pane};

/// How the popups were once a message had been handled.
pub struct Handled {
    /// Whether one opened that no key asked for.
    came_unexpectedly: bool,
    /// Whether none was in use.
    was_free: bool,
}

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
    /// Whether one opened since the last message, rather than waited or was shown over another.
    arrived: bool,
    /// Whether the last key pressed started what answers with a popup, which is then expected.
    asked_for: bool,
    /// What worked out the menu in use.
    planned: Option<Effect>,
    /// The prompt for what to filter or search for, which takes the keys before the popup in use,
    /// whose menu it may filter.
    prompt: Option<SearchPrompt>,
    /// What each was filtered or searched for before, the latest last.
    searched_before: HashMap<Searched, Vec<String>>,
    /// The commands run from the shell prompt, the latest first.
    shell_commands: Vec<String>,
    /// The summary and description of a commit message popup closed without committing, to open
    /// with next time.
    kept_message: Option<(String, String)>,
}

/// What a key did to the popup in use that the rest has to act on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Answer {
    Nothing,
    /// It can't be done, which left the popup open.
    Refused(&'static str),
    Confirmed(Confirmed),
    Declined(Confirmed),
    Chosen(Chosen),
    /// To filter the menu in use.
    Search,
    Prompted {
        text: String,
        then: Prompted,
    },
    Credential(String),
    /// To open a consumer, or to look for others.
    Consumers(consumers::Outcome),
    /// The message is to be used. The popup stays open until it is.
    Message(CommitMessage),
    /// To offer what else can be done with the message.
    MessageMenu,
    /// To open a box that starts with `suggested`.
    Write {
        title: String,
        suggested: String,
        then: Written,
    },
    Sent(TextBox),
    /// The box closed without sending what was typed.
    Unsent(TextBox),
    ForAgent(TextBox),
    Reply(ThreadReader),
    /// Another thread is shown.
    Turned(Thread),
    /// The threads are read, and the diff can go back to where it was.
    Read(pane::Place),
}

/// What a key typed into the search prompt has to change.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Searching {
    /// Nothing, as the text is the same.
    Unchanged,
    Typed,
    /// The prompt closed with text in it.
    Confirmed {
        searched: Searched,
        text: String,
    },
    /// The prompt closed without any.
    Ended(Searched),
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

    fn shown_mut(&mut self) -> Option<&mut Popup> {
        Some(&mut self.shown.as_mut()?.popup)
    }

    /// The question that the popup in use asks.
    pub fn question(&self) -> Option<u64> {
        self.shown.as_ref()?.question
    }

    /// The popups of another repository, with what lasts as long as poorgit runs.
    pub fn in_another_repository(self) -> Self {
        Self {
            shell_commands: self.shell_commands,
            ..Self::default()
        }
    }

    /// Whether a popup or the search prompt is open, which others wait for.
    pub fn in_use(&self) -> bool {
        self.shown.is_some() || self.prompt.is_some()
    }

    /// Opens `popup`, once the one in use, if any, is closed.
    pub fn open(&mut self, popup: Popup) {
        if self.in_use() {
            self.wait(Waiting::Popup(Box::new(popup)));
        } else {
            self.show(popup);
            self.arrived = true;
        }
    }

    /// Leaves the question of the event being handled to do without, as it is too late to ask it.
    pub fn turn_away(&mut self) {
        self.unasked = None;
    }

    /// Takes stock once a message has been handled, before those that wait are opened. After a key
    /// or the mouse, `asked_for` is whether that started what answers with a popup.
    pub fn handled(&mut self, asked_for: Option<bool>) -> Handled {
        if let Some(asked_for) = asked_for {
            self.asked_for = asked_for;
        }
        self.end_menu_filter();
        let came_unexpectedly = std::mem::take(&mut self.arrived) && !self.is_expected();
        Handled {
            came_unexpectedly: came_unexpectedly && asked_for.is_none(),
            was_free: self.shown.is_none(),
        }
    }

    /// Once those that waited have been opened, holds keys back from a popup that nobody was ready
    /// for, giving the number to call `read` with when it has been read.
    pub fn opened_waiting(&mut self, before: &Handled) -> Option<u64> {
        let must_be_read = before.came_unexpectedly || (before.was_free && self.shown.is_some());
        let number = must_be_read.then(|| {
            self.opened += 1;
            self.opened
        });
        // With none left in use, the next takes keys at once, whatever worked it out.
        if self.shown.is_none() {
            self.read_all();
            self.planned = None;
        }
        number
    }

    /// Whether the popup in use answers the last key pressed.
    fn is_expected(&self) -> bool {
        self.asked_for
            && matches!(
                self.shown(),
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

    /// Whether the menu that `plan` worked out can open now. Otherwise it is worked out again once
    /// the popup in use is closed, if that isn't the same menu.
    pub fn may_open_planned(&mut self, plan: Effect) -> bool {
        if !self.in_use() {
            self.planned = Some(plan);
            return true;
        }
        if self.planned.as_ref() != Some(&plan) {
            self.wait(Waiting::Plan(Box::new(plan)));
        }
        false
    }

    pub fn prompt(&self) -> Option<&SearchPrompt> {
        self.prompt.as_ref()
    }

    pub fn start_search(&mut self, searched: Searched) {
        self.prompt = Some(SearchPrompt::new(searched));
    }

    /// Edits what is in the prompt, or closes it.
    pub fn prompt_key(&mut self, key: &Key, keys: &UniversalKeys) -> Searching {
        let Some(prompt) = &mut self.prompt else {
            return Searching::Unchanged;
        };
        let searched = prompt.searched;
        let before = self.searched_before.entry(searched).or_default();
        let text_before = prompt.input.text().to_owned();
        let answer = prompt.key(key, keys, before);
        let text = prompt.input.text().to_owned();
        match answer {
            search::Answer::Typed if text == text_before => Searching::Unchanged,
            search::Answer::Typed => Searching::Typed,
            search::Answer::Confirm if !text.is_empty() => {
                before.push(text.clone());
                self.prompt = None;
                Searching::Confirmed { searched, text }
            }
            search::Answer::Confirm | search::Answer::Cancel => {
                self.prompt = None;
                Searching::Ended(searched)
            }
        }
    }

    /// Closes the prompt that filters a menu, once the menu has closed.
    fn end_menu_filter(&mut self) {
        if !matches!(self.shown(), Some(Popup::Menu(_))) {
            self.prompt
                .take_if(|prompt| prompt.searched == Searched::Menu);
        }
    }

    /// The menu in use, if it filters as it is typed.
    fn menu_filtered_as_typed(&self) -> Option<&Menu> {
        match self.shown() {
            Some(Popup::Menu(menu)) => Some(menu).filter(|menu| menu.filters_as_typed),
            _ => None,
        }
    }

    /// Whether what is typed next starts to filter the menu in use.
    pub fn typing_filters(&self) -> bool {
        self.prompt.is_none() && self.menu_filtered_as_typed().is_some()
    }

    /// The prompt of the filter row under the open menu, if it filters as it is typed and the
    /// filtering has started.
    pub fn menu_filter(&self) -> Option<&SearchPrompt> {
        self.prompt
            .as_ref()
            .filter(|_| self.menu_filtered_as_typed().is_some())
    }

    /// Whether `key` moves through or picks from a menu that filters as it is typed, rather than
    /// being typed into its filter. As in the fork, the menu's own keys drive it until the
    /// filtering starts, and then only those that type nothing.
    pub fn drives_filtered_menu(&self, key: &Key, keys: &UniversalKeys) -> bool {
        self.menu_filtered_as_typed().is_some()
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

    /// Has the popup in use take `key`, over the screen's `body`. Threads take theirs with
    /// `threads_key`.
    pub fn key(&mut self, key: &Key, bindings: &Keybindings, body: Rect) -> Answer {
        let keys = &bindings.universal;
        match self.shown_mut() {
            Some(Popup::Consumers(_)) => self.consumers_key(key, keys, body),
            Some(Popup::Confirm {
                title,
                prompt,
                offset,
                then,
            }) => {
                let outcome = MessageBox::new(title, prompt)
                    .with_rows_above(then.rows_above(prompt, body))
                    .key(keys, key, body, offset);
                let then = then.clone();
                match outcome {
                    Outcome::Confirmed => {
                        self.close();
                        Answer::Confirmed(then)
                    }
                    Outcome::Closed => {
                        self.close();
                        Answer::Declined(then)
                    }
                    Outcome::Stays => match then.merge_with_message() {
                        Some((pull_request, merge, message)) if keys.edit.contains(key) => {
                            let title = title.clone();
                            self.close();
                            Answer::Write {
                                title,
                                suggested: merging::message_text(message),
                                then: Written::Merge {
                                    pull_request: pull_request.clone(),
                                    merge: merge.clone(),
                                },
                            }
                        }
                        _ => Answer::Nothing,
                    },
                }
            }
            Some(Popup::Alert {
                title,
                message,
                offset,
            }) => {
                let outcome = MessageBox::new(title, message).key(keys, key, body, offset);
                if outcome != Outcome::Stays {
                    self.close();
                }
                Answer::Nothing
            }
            Some(Popup::CommitMessage(_)) => self.message_key(key, bindings),
            Some(Popup::TextBox(_)) => self.text_box_key(key, bindings),
            Some(Popup::Menu(_)) => self.menu_key(key, keys, body),
            Some(Popup::Credential { input, .. }) => {
                // As lazygit, closing the popup answers with nothing rather than stopping git.
                let answer = match text_field::key(input, key, &keys.confirm, &keys.return_) {
                    Outcome::Confirmed => input.text().to_owned(),
                    Outcome::Closed => String::new(),
                    Outcome::Stays => return Answer::Nothing,
                };
                self.close();
                Answer::Credential(answer)
            }
            Some(Popup::Prompt { input, then, .. }) => {
                let older = keys.prev_item.contains(key);
                if (older || keys.next_item.contains(key)) && !key.types_text() {
                    self.recall_shell_command(older);
                    return Answer::Nothing;
                }
                let outcome = text_field::key(input, key, &keys.confirm, &keys.return_);
                let (text, then) = (input.text().to_owned(), then.clone());
                if outcome != Outcome::Stays {
                    self.close();
                }
                if outcome == Outcome::Confirmed {
                    Answer::Prompted { text, then }
                } else {
                    Answer::Nothing
                }
            }
            Some(Popup::Threads(_)) | None => Answer::Nothing,
        }
    }

    /// Picks an item of the menu, moves through them, or closes it.
    fn menu_key(&mut self, key: &Key, keys: &UniversalKeys, body: Rect) -> Answer {
        let Some(Popup::Menu(menu)) = self.shown_mut() else {
            return Answer::Nothing;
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
                return Answer::Search;
            } else if keys.return_.contains(key) {
                if menu.items.filter().is_some() {
                    menu.items.set_filter(None);
                } else {
                    self.close();
                }
            }
            None
        };
        match chosen {
            Some(chosen) => {
                self.close();
                Answer::Chosen(chosen)
            }
            None => Answer::Nothing,
        }
    }

    /// Moves through the consumers, picks one to open, changes the depth, or closes them.
    fn consumers_key(&mut self, key: &Key, keys: &UniversalKeys, body: Rect) -> Answer {
        let height = layout::popup_rows(body);
        let Some(Popup::Consumers(popup)) = self.shown_mut() else {
            return Answer::Nothing;
        };
        let prompt = popup.prompt_rows();
        let selected = popup.list().key(keys, key, prompt + popup.selected, height);
        let outcome = if let Some(row) = selected {
            popup.selected = row - prompt;
            return Answer::Nothing;
        } else if keys.confirm.contains(key) {
            popup.confirm()
        } else if *key == consumers::DEPTH_KEY {
            consumers::Outcome::Find(popup.request.deeper())
        } else if keys.return_.contains(key) || keys.quit.contains(key) {
            consumers::Outcome::Close
        } else {
            return Answer::Nothing;
        };
        if !matches!(outcome, consumers::Outcome::Find(_)) {
            self.close();
        }
        Answer::Consumers(outcome)
    }

    /// Types in the box, sends it, or closes it.
    fn text_box_key(&mut self, key: &Key, bindings: &Keybindings) -> Answer {
        let keys = &bindings.universal;
        let Some(Popup::TextBox(text_box)) = self.shown_mut() else {
            return Answer::Nothing;
        };
        let answer = if text_box.offers_agent && bindings.main.send_to_agent.contains(key) {
            Answer::ForAgent
        } else {
            let input = &mut text_box.input;
            match text_field::key(input, key, &keys.confirm_in_editor, &keys.return_) {
                Outcome::Confirmed => Answer::Sent,
                Outcome::Closed => Answer::Unsent,
                Outcome::Stays => return Answer::Nothing,
            }
        };
        let text_box = text_box.clone();
        let answer = answer(text_box);
        if let Answer::Sent(text_box) = &answer
            && text_box.input.text().trim().is_empty()
            && let Some(refused) = text_box.then.refuses_empty()
        {
            return Answer::Refused(refused);
        }
        self.close();
        answer
    }

    /// Types in the commit message, switches between the summary and the description, uses it, or
    /// closes it with the message kept for next time.
    fn message_key(&mut self, key: &Key, bindings: &Keybindings) -> Answer {
        if bindings.commit_message.commit_menu.contains(key) {
            return Answer::MessageMenu;
        }
        let keys = &bindings.universal;
        let Some(Popup::CommitMessage(popup)) = self.shown_mut() else {
            return Answer::Nothing;
        };
        if keys.return_.contains(key) {
            let is_commit = matches!(popup.purpose, Purpose::Commit { .. });
            let message = popup.message();
            if is_commit && message != popup.initial {
                self.keep_message(message);
            }
            self.close();
        } else if keys.toggle_panel.contains(key) {
            popup.in_description = !popup.in_description;
        } else if keys.confirm_in_editor.contains(key)
            || (!popup.in_description && keys.confirm.contains(key))
        {
            if !popup.summary.text().trim().is_empty() {
                return Answer::Message(popup.clone());
            }
            return Answer::Refused(match popup.purpose {
                Purpose::Tag { .. } => "A tag needs a name",
                _ => "You cannot commit without a commit message",
            });
        } else {
            popup.focused_mut().key(key);
        }
        Answer::Nothing
    }

    /// Scrolls the thread shown, of `rows` rows in pages of `page`, shows another, replies to it,
    /// or closes them.
    pub fn threads_key(
        &mut self,
        key: &Key,
        bindings: &Keybindings,
        (page, rows): (usize, usize),
    ) -> Answer {
        let keys = &bindings.universal;
        let Some(Popup::Threads(reader)) = self.shown_mut() else {
            return Answer::Nothing;
        };
        if bindings.main.comment.contains(key) {
            return Answer::Reply(reader.clone());
        }
        if let Some(scroll) = Scroll::by_key(keys, key, page) {
            reader.offset = scroll.apply(reader.offset, page, rows);
            return Answer::Nothing;
        }
        if keys.return_.contains(key) || keys.confirm.contains(key) {
            let before = reader.before;
            self.close();
            return Answer::Read(before);
        }
        let shown = if keys.prev_block.contains(key) {
            reader.shown.checked_sub(1)
        } else if keys.next_block.contains(key) {
            Some(reader.shown + 1)
        } else {
            None
        };
        let Some((shown, thread)) =
            shown.and_then(|shown| Some((shown, reader.threads.get(shown)?.clone())))
        else {
            return Answer::Nothing;
        };
        reader.shown = shown;
        reader.offset = 0;
        Answer::Turned(thread)
    }

    /// Shows only the items of the menu in use that match `filter`, from the first if `first`. As
    /// the fork's keybindings menu, `@` filters by the items' keys.
    pub fn filter_menu(&mut self, filter: Option<Filter>, first: bool) {
        let Some(Popup::Menu(menu)) = self.shown_mut() else {
            return;
        };
        let by_keys = filter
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
    }

    /// Has the menu titled `title` list what `items` makes of its own, if it is the one in use.
    pub fn update_menu(
        &mut self,
        title: &str,
        height: usize,
        items: impl FnOnce(Vec<MenuItem>) -> Vec<MenuItem>,
    ) {
        if let Some(Popup::Menu(menu)) = self.shown_mut()
            && menu.title == title
        {
            let shown = std::mem::take(&mut menu.items.items);
            menu.items.set(items(shown), height);
        }
    }

    /// Has the question whether to leave, if it is the one in use, ask `prompt`.
    pub fn update_leaving(&mut self, leaving: String) {
        if let Some(Popup::Confirm {
            prompt,
            then: Confirmed::Leave(_),
            ..
        }) = self.shown_mut()
        {
            *prompt = leaving;
        }
    }

    /// Puts `message` in place of the commit message being typed.
    pub fn replace_message(&mut self, message: &str) {
        if let Some(Popup::CommitMessage(popup)) = self.shown_mut() {
            popup.clear();
            popup.paste(message);
        }
    }

    pub fn add_co_author(&mut self, author: &str) {
        if let Some(Popup::CommitMessage(popup)) = self.shown_mut() {
            popup.add_co_author(author);
        }
    }

    /// Types `text` into the prompt, or into the popup in use, as one line where that takes one.
    pub fn paste(&mut self, text: &str) {
        let line = text.trim_matches(['\r', '\n']);
        let line = line.replace("\r\n", " ").replace(['\r', '\n', '\t'], " ");
        if let Some(prompt) = &mut self.prompt {
            prompt.input.insert(&line);
            return;
        }
        match self.shown_mut() {
            Some(Popup::CommitMessage(popup)) => popup.paste(text),
            Some(Popup::TextBox(text_box)) => text_box.input.insert(text),
            Some(Popup::Prompt { input, .. } | Popup::Credential { input, .. }) => {
                input.insert(&line);
            }
            _ => {}
        }
    }

    /// Takes in the commands run from the shell prompt before poorgit started.
    pub fn restore_shell_commands(&mut self, commands: Vec<String>) {
        self.shell_commands = commands;
    }

    /// Goes to an older or newer command in the shell prompt, if that is what is in use.
    fn recall_shell_command(&mut self, older: bool) {
        if let Some(Asking {
            popup:
                Popup::Prompt {
                    input,
                    recalled,
                    then: Prompted::ShellCommand,
                    ..
                },
            ..
        }) = &mut self.shown
        {
            recalled.step(older, self.shell_commands.iter(), input);
        }
    }

    pub fn ran_shell_command(&mut self, command: &str) {
        add_shell_command(&mut self.shell_commands, command);
    }

    /// The commit message to go on with, if one was kept.
    pub fn kept_message(&self) -> Option<&(String, String)> {
        self.kept_message.as_ref()
    }

    /// Keeps the summary and description `message` to go on with.
    pub fn keep_message(&mut self, message: (String, String)) {
        let is_empty = message.0.is_empty() && message.1.is_empty();
        self.kept_message = (!is_empty).then_some(message);
    }

    pub fn forget_message(&mut self) {
        self.kept_message = None;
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

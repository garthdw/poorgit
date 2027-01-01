//! The popup in use, what waits for it to close, the questions they ask, and what was typed in
//! those before.

use std::collections::{HashMap, VecDeque};

use poorgit_config::add_shell_command;
use poorgit_git::Head;

use crate::app::Effect;
use crate::keybindings::{Key, UniversalKeys};
use crate::popup::{Menu, Popup, Prompted};
use crate::search::{Answer, SearchPrompt, Searched};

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

    pub fn shown_mut(&mut self) -> Option<&mut Popup> {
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

    /// Takes note of whether the key just pressed started what answers with a popup.
    pub fn expect(&mut self, asked_for: bool) {
        self.asked_for = asked_for;
    }

    /// Whether a popup has opened since this was last called that doesn't answer the last key
    /// pressed.
    pub fn take_unexpected(&mut self) -> bool {
        std::mem::take(&mut self.arrived) && !self.is_expected()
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

    /// With no popup left in use, has the next take keys at once, whatever worked it out.
    pub fn settle(&mut self) {
        if self.shown.is_none() {
            self.read_all();
            self.planned = None;
        }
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
            Answer::Typed if text == text_before => Searching::Unchanged,
            Answer::Typed => Searching::Typed,
            Answer::Confirm if !text.is_empty() => {
                before.push(text.clone());
                self.prompt = None;
                Searching::Confirmed { searched, text }
            }
            Answer::Confirm | Answer::Cancel => {
                self.prompt = None;
                Searching::Ended(searched)
            }
        }
    }

    /// Closes the prompt that filters a menu, once the menu has closed.
    pub fn end_menu_filter(&mut self) {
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
    pub fn recall_shell_command(&mut self, older: bool) {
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

    /// Holds keys back from the popup in use until it has been read, giving the number to call
    /// `read` with then.
    pub fn give_time_to_read(&mut self) -> u64 {
        self.opened += 1;
        self.opened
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

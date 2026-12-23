//! lazygit's command log, in the extras window under the diff panes: a header saying how to
//! hide or focus it, a random tip, and the git commands poorgit runs that change something.

use crate::Config;
use crate::keybindings::Keybinding;
use poorgit_core::{BranchOp, Change, Checkout, Command, CommitOp, RemoteOp, SyncOp, TagOp};
use poorgit_git::Resolution;
use poorgit_git::command_log::Logged;

/// What the command log shows, oldest first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Entry {
    Header(String),
    Tip(String),
    /// What the commands after it are for, such as `Commit`.
    Action(String),
    /// A git command, as a shell would show it.
    Command(String),
    /// What the command before it printed, carriage returns and all.
    Output(String),
}

impl Entry {
    /// The lines of what a command printed, each as last overwritten after a carriage return,
    /// as a terminal would leave it.
    pub fn output_lines(output: &str) -> Vec<&str> {
        let mut lines: Vec<&str> = output
            .lines()
            .map(|line| {
                line.rsplit('\r')
                    .find(|piece| !piece.is_empty())
                    .unwrap_or("")
            })
            .collect();
        while lines.last().is_some_and(|line| line.trim().is_empty()) {
            lines.pop();
        }
        lines
    }
}

#[derive(Debug)]
pub struct CommandLog {
    pub entries: Vec<Entry>,
    /// Whether it shows, which `gui.showCommandLog` starts and its menu toggles.
    shown: bool,
    pub focused: bool,
    /// The first row shown once scrolled, or `None` to follow the last, as lazygit's
    /// `Autoscroll` does until the log is scrolled.
    offset: Option<usize>,
    /// The hooks running, whose output it shows.
    hooks_running: usize,
    /// Whether it shows only while they run.
    shown_for_hooks: bool,
}

impl CommandLog {
    pub fn new(config: &Config) -> Self {
        let key = all_keys(&config.keybinding.universal.extras_menu);
        Self {
            entries: vec![Entry::Header(format!(
                "You can hide/focus this panel by pressing '{key}'"
            ))],
            shown: config.gui.show_command_log,
            focused: false,
            offset: None,
            hooks_running: 0,
            shown_for_hooks: false,
        }
    }

    pub fn shown(&self) -> bool {
        self.shown
    }

    /// Shows or hides it as the user asks, which a hook finishing then leaves alone.
    pub fn set_shown(&mut self, shown: bool) {
        self.shown = shown;
        self.shown_for_hooks = false;
    }

    /// Shows it while a hook runs, for what the hook prints to be seen as it does: a commit or
    /// push gives no other sign of what it is waiting on.
    pub fn hook_started(&mut self) {
        self.hooks_running += 1;
        if !self.shown {
            self.shown = true;
            self.shown_for_hooks = true;
        }
    }

    /// Hides it again once the last hook running has finished, if it was hidden before and
    /// hasn't been shown or focused since, nor has what ran one `failed`: what the hook printed
    /// may say why.
    pub fn hook_finished(&mut self, failed: bool) {
        self.hooks_running = self.hooks_running.saturating_sub(1);
        if failed {
            self.shown_for_hooks = false;
        }
        if self.hooks_running == 0 && self.shown_for_hooks && !self.focused {
            self.set_shown(false);
        }
    }

    /// Adds one of lazygit's tips, picked by `seed`, as lazygit's `getRandomTip`: those of its
    /// tips that are about what poorgit does too.
    pub fn add_tip(&mut self, config: &Config, seed: u64) {
        let tips = tips(config);
        let index = usize::try_from(seed % u64::try_from(tips.len()).unwrap_or(1)).unwrap_or(0);
        if let Some(tip) = tips.into_iter().nth(index) {
            self.entries.push(Entry::Tip(tip));
        }
    }

    pub fn action(&mut self, action: String) {
        self.entries.push(Entry::Action(action));
    }

    pub fn log(&mut self, logged: Logged) {
        match logged {
            Logged::Command(command) => self.entries.push(Entry::Command(command)),
            Logged::Output(more) => match self.entries.last_mut() {
                Some(Entry::Output(output)) => output.push_str(&more),
                _ => self.entries.push(Entry::Output(more)),
            },
        }
    }

    /// The rows the entries take: a tip's or a command's lines, the blank line after the
    /// header, and a command's output under a blank line and lazygit's `Git output:`.
    pub fn rows(&self) -> usize {
        self.entries
            .iter()
            .map(|entry| match entry {
                Entry::Header(_) => 2,
                Entry::Tip(text) | Entry::Action(text) | Entry::Command(text) => {
                    text.lines().count().max(1)
                }
                Entry::Output(output) => 2 + Entry::output_lines(output).len(),
            })
            .sum()
    }

    /// The first row shown in a window `height` rows tall: the one scrolled to, or where the
    /// last row is at the bottom.
    pub fn offset(&self, height: usize) -> usize {
        let last = self.rows().saturating_sub(height);
        self.offset.map_or(last, |offset| offset.min(last))
    }

    /// Scrolls `by` rows, down if positive, in a window `height` rows tall, following the last
    /// row again once scrolled to it.
    pub fn scroll(&mut self, by: isize, height: usize) {
        let last = self.rows().saturating_sub(height);
        let offset = self.offset(height).saturating_add_signed(by).min(last);
        self.offset = (offset < last).then_some(offset);
    }

    /// Follows the last row again, as lazygit does once the log loses focus.
    pub fn follow(&mut self) {
        self.offset = None;
    }

    /// Its window's height, border included, in a terminal `height` rows tall, as lazygit's
    /// `getExtrasWindowSize`: all there is while focused, one row in a short terminal, and
    /// `gui.commandLogSize` otherwise. `None` while it is hidden.
    pub fn window_height(&self, height: u16, size: u16) -> Option<u16> {
        if !self.shown {
            return None;
        }
        let rows = if self.focused {
            u16::MAX - 2
        } else if height < 40 {
            1
        } else {
            size
        };
        Some(rows.saturating_add(2))
    }
}

/// The action `command` is for, worded as lazygit's `Actions` word it, or `None` for one that runs
/// no git command that changes anything.
pub fn action(command: &Command) -> Option<String> {
    let label = match command {
        Command::Change(Change::Branch(op))
        | Command::Change(Change::Checkout(Checkout { op, .. })) => match op {
            BranchOp::Checkout(_) | BranchOp::CheckoutPrevious | BranchOp::CheckoutRemote(_) => {
                "Checkout branch"
            }
            BranchOp::Create { .. } => "Create branch",
            BranchOp::Rename { .. } => "Rename branch",
            BranchOp::SetUpstream { .. } => "Set branch upstream",
            BranchOp::UnsetUpstream(_) => "Unset branch upstream",
            BranchOp::Delete { .. } => "Delete local branch",
        },
        Command::Change(Change::Tag(TagOp::Create { message, .. })) if message.is_empty() => {
            "Create lightweight tag"
        }
        Command::Change(Change::Tag(TagOp::Create { .. })) => "Create annotated tag",
        Command::Change(Change::Tag(TagOp::Delete(_))) => "Delete local tag",
        Command::Change(Change::Remote(op)) => match op {
            RemoteOp::Add { .. } => "Add remote",
            RemoteOp::Edit { .. } => "Update remote",
            RemoteOp::Remove(_) => "Remove remote",
        },
        Command::Change(Change::Undo { redo: false, .. }) => "Undo",
        Command::Change(Change::Undo { redo: true, .. }) => "Redo",
        Command::Change(Change::AddWorktree { .. }) => "Add worktree",
        Command::Change(Change::Sync(op)) => match op {
            SyncOp::Fetch | SyncOp::FetchRemote(_) => "Fetch",
            SyncOp::Pull { .. } => "Pull",
            SyncOp::Push { .. } => "Push",
            SyncOp::PushTag { .. } => "Push tag",
            SyncOp::FastForward(_) => "Fast forward branch",
            SyncOp::DeleteRemoteBranches(_) => "Delete remote branch",
            SyncOp::DeleteBranches(_) => "Delete local and remote branch",
        },
        Command::BuildPatch(_) => "Copy patch to clipboard",
        Command::Change(Change::SetGithubBaseRemote(_)) => {
            "Select base repository for pull requests"
        }
        // Lines of a diff, staged or unstaged, as lazygit's staging logs them.
        Command::Change(Change::Stage(_)) | Command::Change(Change::StageEntities { .. }) => {
            "Apply patch"
        }
        Command::Change(Change::StageAll) => "Stage all files",
        Command::Change(Change::Commit(CommitOp::Commit { .. }))
        | Command::Change(Change::Commit(CommitOp::InEditor)) => "Commit",
        Command::Change(Change::Commit(CommitOp::Amend)) => "Amend commit",
        Command::Change(Change::Commit(CommitOp::RewordHeadInEditor)) => "Reword commit",
        Command::Change(Change::ResolveConflict { resolution, .. }) => match resolution {
            Resolution::Ours | Resolution::Theirs => "Resolve merge conflict",
            Resolution::Keep => "Resolve by keeping file",
            Resolution::Delete => "Resolve by deleting file",
        },
        Command::Change(Change::WriteFile { .. }) | Command::Change(Change::MergeFile { .. }) => {
            "Resolve merge conflict"
        }
        Command::Change(Change::Commit(CommitOp::MergeTool)) => "Open merge tool",
        _ => return None,
    };
    Some(label.to_owned())
}

/// All of a binding's keys, as lazygit's `Keybinding.String` joins them.
fn all_keys(binding: &Keybinding) -> String {
    let labels: Vec<String> = binding.0.iter().map(ToString::to_string).collect();
    labels.join(" or ")
}

/// lazygit's tips about what poorgit does too, worded as lazygit words them.
fn tips(config: &Config) -> Vec<String> {
    let keys = &config.keybinding;
    let key = all_keys;
    vec![
        format!(
            "To start an interactive rebase, press '{}' on a commit. You can always abort the \
             rebase by pressing '{}' and selecting 'abort'",
            key(&keys.universal.edit),
            key(&keys.universal.create_rebase_options_menu),
        ),
        format!(
            "to hard reset onto your current upstream branch, press '{}' in the files panel",
            key(&keys.commits.view_reset_options),
        ),
        format!(
            "To push a tag, navigate to the tag in the tags tab and press '{}'",
            key(&keys.branches.push_tag),
        ),
        format!(
            "You can view the individual files of a stash entry by pressing '{}'",
            key(&keys.universal.go_into),
        ),
        format!(
            "press '{}' on a commit to drop it (delete it)",
            key(&keys.universal.remove),
        ),
        format!(
            "If you need to pull out the big guns to resolve merge conflicts, you can press '{}' \
             in the files panel to open merge options",
            key(&keys.files.open_merge_options),
        ),
        format!(
            "To revert a commit, press '{}' on that commit",
            key(&keys.commits.revert_commit),
        ),
        format!(
            "You can page through the items of a panel using '{}' and '{}'",
            key(&keys.universal.prev_page),
            key(&keys.universal.next_page),
        ),
        format!(
            "You can jump to the top/bottom of a panel using '{}' and '{}'",
            key(&keys.universal.goto_top),
            key(&keys.universal.goto_bottom),
        ),
        format!(
            "To collapse/expand a directory, press '{}'",
            key(&keys.universal.go_into),
        ),
        format!(
            "You can append your staged changes to an older commit by pressing '{}' on that commit",
            key(&keys.commits.amend_to_commit),
        ),
        format!(
            "You can amend the last commit with your new file changes by pressing '{}' in the \
             files panel",
            key(&keys.files.amend_last_commit),
        ),
        "`git commit` is really just the programmer equivalent of saving your game. Always do it \
         before embarking on an ambitious change!"
            .into(),
        "Try to separate commits that refactor code from commits that add new functionality: if \
         they're squashed into one commit, it can be hard to spot what's new."
            .into(),
        "If you ever want to experiment, it's easy to create a new branch off your current one \
         and go nuts, then delete it afterwards"
            .into(),
        "Always read through the diff of your changes before assigning somebody to review your \
         code. Better for you to catch any silly mistakes than your colleagues!"
            .into(),
        "If something goes wrong, you can always checkout a commit from your reflog to return to \
         an earlier state"
            .into(),
        "The stash is a good place to save snippets of code that you always find yourself adding \
         when debugging."
            .into(),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use poorgit_core::{Command, RebaseOp};
    use poorgit_git::{OperationStep, TodoEdit};
    use pretty_assertions::assert_eq;

    #[test]
    fn follows_the_last_row_until_scrolled_up() {
        let mut log = CommandLog::new(&Config::default());
        for index in 0..10 {
            log.log(Logged::Command(format!("git commit -m {index}")));
        }
        assert_eq!(log.rows(), 12);
        assert_eq!(log.offset(4), 8, "the last four rows");
        log.scroll(-3, 4);
        assert_eq!(log.offset(4), 5);
        log.log(Logged::Command("git push".into()));
        assert_eq!(log.offset(4), 5, "scrolled, it stays");
        log.scroll(10, 4);
        log.log(Logged::Command("git fetch".into()));
        assert_eq!(log.offset(4), 10, "back at the end, it follows again");
    }

    #[test]
    fn gathers_a_commands_output_under_it() {
        let mut log = CommandLog::new(&Config::default());
        log.log(Logged::Command("git push".into()));
        log.log(Logged::Output("pre-push: lint\n".into()));
        log.log(Logged::Output("Writing objects:  50%\r".into()));
        log.log(Logged::Output("Writing objects: 100%\n".into()));
        log.log(Logged::Command("git push origin --delete old".into()));
        log.log(Logged::Output("pre-push: lint\n".into()));
        let outputs: Vec<Vec<&str>> = log
            .entries
            .iter()
            .filter_map(|entry| match entry {
                Entry::Output(output) => Some(Entry::output_lines(output)),
                _ => None,
            })
            .collect();
        assert_eq!(
            outputs,
            [
                vec!["pre-push: lint", "Writing objects: 100%"],
                vec!["pre-push: lint"]
            ]
        );
        assert_eq!(log.rows(), 2 + 1 + 4 + 1 + 3);
    }

    #[test]
    fn shows_while_hooks_run() {
        let mut log = CommandLog::new(&Config::default());
        log.set_shown(false);
        log.hook_started();
        log.hook_started();
        assert!(log.shown());
        log.hook_finished(false);
        assert!(log.shown(), "a hook still runs");
        log.hook_finished(false);
        assert!(!log.shown(), "hidden as it was");

        log.hook_started();
        log.set_shown(true);
        log.hook_finished(false);
        assert!(log.shown(), "the user wants it shown now");

        log.hook_started();
        log.hook_finished(false);
        assert!(log.shown(), "shown before, it stays");
    }

    #[test]
    fn stays_shown_once_what_ran_a_hook_fails() {
        let mut log = CommandLog::new(&Config::default());
        log.set_shown(false);
        log.hook_started();
        log.hook_started();
        log.hook_finished(true);
        log.hook_finished(false);
        assert!(log.shown(), "for what the hook printed to be read");
    }

    #[test]
    fn names_every_key_in_its_tips() {
        let tips = tips(&Config::default());
        let tip = "You can jump to the top/bottom of a panel using '< or <home>' and '> or <end>'";
        assert!(tips.iter().any(|other| other == tip), "{tips:#?}");
    }

    #[test]
    fn words_actions_as_lazygit_does() {
        let action = |command: Command| action(&command);
        assert_eq!(
            action(Command::Change(Change::Commit(CommitOp::Commit {
                summary: "fix".into(),
                description: String::new(),
                skip_hooks: false,
            })))
            .as_deref(),
            Some("Commit")
        );
        assert_eq!(
            RebaseOp::Step(poorgit_git::Operation::Rebase, OperationStep::Abort).action(),
            "Merge/Rebase: abort"
        );
        assert_eq!(
            RebaseOp::StageAndContinue {
                operation: poorgit_git::Operation::Merge,
                stage: vec!["a".into()],
            }
            .action(),
            "Merge/Rebase: continue"
        );
        for (by, action) in [(2, "Move commit down"), (-1, "Move commit up")] {
            let targets = Vec::new();
            assert_eq!(RebaseOp::MoveTodos { targets, by }.action(), action);
            // Past a branch, staying where it is.
            let past_branch = RebaseOp::Move {
                base: None,
                edit: TodoEdit::Break(Vec::new()),
                down: by > 0,
                by: 0,
            };
            assert_eq!(past_branch.action(), action);
        }
        assert_eq!(
            action(Command::Change(Change::Tag(TagOp::Create {
                name: "v1".into(),
                at: None,
                message: String::new(),
            })))
            .as_deref(),
            Some("Create lightweight tag")
        );
        assert_eq!(action(Command::Refresh), None, "it changes nothing");
    }

    #[test]
    fn sizes_its_window_as_lazygit_does() {
        let mut log = CommandLog::new(&Config::default());
        assert_eq!(log.window_height(40, 8), Some(10));
        assert_eq!(
            log.window_height(39, 8),
            Some(3),
            "one row in a short terminal"
        );
        log.focused = true;
        assert_eq!(log.window_height(40, 8), Some(u16::MAX), "all there is");
        log.set_shown(false);
        assert_eq!(log.window_height(40, 8), None);
    }
}

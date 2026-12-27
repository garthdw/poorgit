//! lazygit's `keybinding` settings, as the TUI reads them from `config.yml`.

use std::borrow::Cow;
use std::fmt;

use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde::de::{SeqAccess, Visitor};
use serde::{Deserialize, Deserializer};

#[derive(Debug, Clone, Default, PartialEq, Deserialize, JsonSchema)]
#[serde(default, rename_all = "camelCase")]
pub struct Keybindings {
    #[serde(deserialize_with = "UniversalKeys::merged")]
    pub universal: UniversalKeys,
    pub status: StatusKeys,
    pub files: FilesKeys,
    pub branches: BranchesKeys,
    pub commits: CommitsKeys,
    pub amend_attribute: AmendAttributeKeys,
    pub commit_message: CommitMessageKeys,
    pub commit_files: CommitFilesKeys,
    pub stash: StashKeys,
    pub submodules: SubmodulesKeys,
    pub main: MainKeys,
}

/// lazygit's `keybinding.amendAttribute`, the amend attribute menu's keys.
#[derive(Debug, Clone, PartialEq, Deserialize, JsonSchema)]
#[serde(default, rename_all = "camelCase")]
pub struct AmendAttributeKeys {
    pub reset_author: Keybinding,
    pub set_author: Keybinding,
    pub add_co_author: Keybinding,
}

impl Default for AmendAttributeKeys {
    fn default() -> Self {
        Self {
            reset_author: keys(&["a"]),
            set_author: keys(&["A"]),
            add_co_author: keys(&["c"]),
        }
    }
}

/// lazygit's `keybinding.submodules`.
#[derive(Debug, Clone, PartialEq, Deserialize, JsonSchema)]
#[serde(default, rename_all = "camelCase")]
pub struct SubmodulesKeys {
    /// Has git's config know where the submodule is cloned from.
    pub init: Keybinding,
    /// Checks out the commit that the repository has of the submodule, cloning it if need be.
    pub update: Keybinding,
    /// Opens the menu that acts on every submodule.
    pub bulk_menu: Keybinding,
}

impl Default for SubmodulesKeys {
    fn default() -> Self {
        Self {
            init: keys(&["i"]),
            update: keys(&["u"]),
            bulk_menu: keys(&["b"]),
        }
    }
}

/// lazygit's `keybinding.status`.
#[derive(Debug, Clone, PartialEq, Deserialize, JsonSchema)]
#[serde(default, rename_all = "camelCase")]
pub struct StatusKeys {
    /// Lists the repositories opened before, to switch to one.
    pub recent_repos: Keybinding,
    /// Shows the log of all branches, or the next of them.
    pub all_branches_log_graph: Keybinding,
    /// Shows the log of all branches, or the previous of them.
    pub all_branches_log_graph_reverse: Keybinding,
}

impl Default for StatusKeys {
    fn default() -> Self {
        Self {
            recent_repos: keys(&["<enter>"]),
            all_branches_log_graph: keys(&["a"]),
            all_branches_log_graph_reverse: keys(&["A"]),
        }
    }
}

/// lazygit's `keybinding.universal`. The deprecated `-alt` keys are folded into their main key
/// on loading, as lazygit does, so read only the main ones.
#[derive(Debug, Clone, PartialEq, Deserialize, JsonSchema)]
#[serde(default = "UniversalKeys::unmerged", rename_all = "camelCase")]
pub struct UniversalKeys {
    pub quit: Keybinding,
    #[serde(rename = "quit-alt1")]
    quit_alt1: Keybinding,
    /// Quits, leaving the shell where it is.
    pub quit_without_changing_directory: Keybinding,
    pub prev_item: Keybinding,
    pub next_item: Keybinding,
    #[serde(rename = "prevItem-alt")]
    prev_item_alt: Keybinding,
    #[serde(rename = "nextItem-alt")]
    next_item_alt: Keybinding,
    pub prev_block: Keybinding,
    pub next_block: Keybinding,
    #[serde(rename = "prevBlock-alt")]
    prev_block_alt: Keybinding,
    #[serde(rename = "nextBlock-alt")]
    next_block_alt: Keybinding,
    #[serde(rename = "prevBlock-alt2")]
    prev_block_alt2: Keybinding,
    #[serde(rename = "nextBlock-alt2")]
    next_block_alt2: Keybinding,
    /// The side panels' keys, top to bottom.
    pub jump_to_block: Vec<Keybinding>,
    pub go_into: Keybinding,
    pub focus_main_view: Keybinding,
    pub toggle_panel: Keybinding,
    /// Stages or unstages what a diff pane has selected.
    pub select: Keybinding,
    pub toggle_range_select: Keybinding,
    pub range_select_up: Keybinding,
    pub range_select_down: Keybinding,
    pub prev_page: Keybinding,
    pub next_page: Keybinding,
    pub goto_top: Keybinding,
    pub goto_bottom: Keybinding,
    #[serde(rename = "gotoTop-alt")]
    goto_top_alt: Keybinding,
    #[serde(rename = "gotoBottom-alt")]
    goto_bottom_alt: Keybinding,
    #[serde(rename = "return")]
    pub return_: Keybinding,
    pub confirm: Keybinding,
    /// Confirms a text input that takes several lines, where enter starts a new line.
    pub confirm_in_editor: Keybinding,
    #[serde(rename = "confirmInEditor-alt")]
    confirm_in_editor_alt: Keybinding,
    pub cycle_diff_renderers: Keybinding,
    pub cycle_diff_renderers_reverse: Keybinding,
    /// Opens the command log's menu.
    pub extras_menu: Keybinding,
    /// Opens the menu of the changes that are running and queued, to cancel one.
    pub queue_menu: Keybinding,
    pub increase_context_in_diff_view: Keybinding,
    pub decrease_context_in_diff_view: Keybinding,
    pub increase_rename_similarity_threshold: Keybinding,
    pub decrease_rename_similarity_threshold: Keybinding,
    pub toggle_whitespace_in_diff_view: Keybinding,
    pub toggle_generated_in_diff_view: Keybinding,
    pub next_screen_mode: Keybinding,
    pub prev_screen_mode: Keybinding,
    pub scroll_up_main: Keybinding,
    pub scroll_down_main: Keybinding,
    #[serde(rename = "scrollUpMain-alt1")]
    scroll_up_main_alt1: Keybinding,
    #[serde(rename = "scrollDownMain-alt1")]
    scroll_down_main_alt1: Keybinding,
    #[serde(rename = "scrollUpMain-alt2")]
    scroll_up_main_alt2: Keybinding,
    #[serde(rename = "scrollDownMain-alt2")]
    scroll_down_main_alt2: Keybinding,
    pub scroll_left: Keybinding,
    pub scroll_right: Keybinding,
    pub refresh: Keybinding,
    /// Lists the repositories opened before, to switch to one.
    pub open_recent_repos: Keybinding,
    /// Asks for a shell command to run.
    pub execute_shell_command: Keybinding,
    /// Opens the diff of what is selected with `git difftool`.
    pub open_diff_tool: Keybinding,
    pub edit_config: Keybinding,
    /// Goes back to the shell poorgit was started from, until it is continued.
    pub suspend_app: Keybinding,
    pub new: Keybinding,
    pub edit: Keybinding,
    pub open_file: Keybinding,
    pub undo: Keybinding,
    pub redo: Keybinding,
    pub push: Keybinding,
    pub pull: Keybinding,
    pub remove: Keybinding,
    pub next_tab: Keybinding,
    pub prev_tab: Keybinding,
    /// Continues, skips or aborts the rebase, merge or the like under way.
    pub create_rebase_options_menu: Keybinding,
    /// What to do with the custom patch.
    pub create_patch_options_menu: Keybinding,
    /// Compares two commits, branches or tags.
    pub diffing_menu: Keybinding,
    #[serde(rename = "diffingMenu-alt")]
    diffing_menu_alt: Keybinding,
    /// Lists only the commits of a path or an author.
    pub filtering_menu: Keybinding,
    /// Filters or searches the focused list or diff.
    pub start_search: Keybinding,
    pub next_match: Keybinding,
    pub prev_match: Keybinding,
    /// Opens the menu of the keys that work where focus is.
    pub option_menu: Keybinding,
    /// Copies the name, path or hash of what is selected, or the selected lines of a diff.
    pub copy_to_clipboard: Keybinding,
}

impl Default for UniversalKeys {
    /// lazygit's defaults, with their `-alt` keys merged as a loaded config's are.
    fn default() -> Self {
        let mut keys = Self::unmerged();
        keys.merge_legacy_alt_keys();
        keys
    }
}

impl UniversalKeys {
    /// lazygit's defaults as a config file overrides them: a file's `-alt` key replaces the
    /// default one before the two are merged.
    fn unmerged() -> Self {
        Self {
            quit: keys(&["q"]),
            quit_alt1: keys(&["<ctrl+c>"]),
            quit_without_changing_directory: keys(&["Q"]),
            prev_item: keys(&["<up>"]),
            next_item: keys(&["<down>"]),
            prev_item_alt: keys(&["k"]),
            next_item_alt: keys(&["j"]),
            prev_block: keys(&["<left>"]),
            next_block: keys(&["<right>"]),
            prev_block_alt: keys(&["h"]),
            next_block_alt: keys(&["l"]),
            prev_block_alt2: keys(&["<backtab>"]),
            next_block_alt2: keys(&["<tab>"]),
            jump_to_block: ["1", "2", "3", "4", "5"].map(|key| keys(&[key])).to_vec(),
            go_into: keys(&["<enter>"]),
            focus_main_view: keys(&["0"]),
            toggle_panel: keys(&["<tab>"]),
            select: keys(&["<space>"]),
            toggle_range_select: keys(&["v"]),
            range_select_up: keys(&["<shift+up>"]),
            range_select_down: keys(&["<shift+down>"]),
            prev_page: keys(&[","]),
            next_page: keys(&["."]),
            goto_top: keys(&["<"]),
            goto_bottom: keys(&[">"]),
            goto_top_alt: keys(&["<home>"]),
            goto_bottom_alt: keys(&["<end>"]),
            return_: keys(&["<esc>"]),
            confirm: keys(&["<enter>"]),
            confirm_in_editor: keys(&[if cfg!(target_os = "macos") {
                "<meta+enter>"
            } else {
                "<ctrl+enter>"
            }]),
            confirm_in_editor_alt: keys(&["<ctrl+s>"]),
            cycle_diff_renderers: keys(&["|"]),
            cycle_diff_renderers_reverse: keys(&["\\"]),
            extras_menu: keys(&["@"]),
            queue_menu: keys(&["&"]),
            increase_context_in_diff_view: keys(&["}"]),
            decrease_context_in_diff_view: keys(&["{"]),
            increase_rename_similarity_threshold: keys(&[")"]),
            decrease_rename_similarity_threshold: keys(&["("]),
            toggle_whitespace_in_diff_view: keys(&["<ctrl+w>"]),
            toggle_generated_in_diff_view: keys(&["<ctrl+g>"]),
            next_screen_mode: keys(&["+"]),
            prev_screen_mode: keys(&["_"]),
            scroll_up_main: keys(&["<pgup>"]),
            scroll_down_main: keys(&["<pgdown>"]),
            scroll_up_main_alt1: keys(&["K"]),
            scroll_down_main_alt1: keys(&["J"]),
            scroll_up_main_alt2: keys(&["<ctrl+u>"]),
            scroll_down_main_alt2: keys(&["<ctrl+d>"]),
            scroll_left: keys(&["H"]),
            scroll_right: keys(&["L"]),
            refresh: keys(&["R"]),
            open_recent_repos: keys(&["<ctrl+r>"]),
            execute_shell_command: keys(&[":"]),
            open_diff_tool: keys(&["<ctrl+t>"]),
            edit_config: keys(&["<alt+shift+c>"]),
            suspend_app: keys(&["<ctrl+z>"]),
            new: keys(&["n"]),
            edit: keys(&["e"]),
            open_file: keys(&["o"]),
            undo: keys(&["z"]),
            redo: keys(&["Z"]),
            push: keys(&["P"]),
            pull: keys(&["p"]),
            remove: keys(&["d"]),
            next_tab: keys(&["]"]),
            prev_tab: keys(&["["]),
            create_rebase_options_menu: keys(&["m"]),
            create_patch_options_menu: keys(&["<ctrl+p>"]),
            diffing_menu: keys(&["W"]),
            diffing_menu_alt: keys(&["<ctrl+e>"]),
            filtering_menu: keys(&["<ctrl+s>"]),
            start_search: keys(&["/"]),
            next_match: keys(&["n"]),
            prev_match: keys(&["N"]),
            option_menu: keys(&["?"]),
            copy_to_clipboard: keys(&["<ctrl+o>"]),
        }
    }

    /// A file's keys, with their `-alt` keys folded in as lazygit does on loading.
    fn merged<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let mut keys = Self::deserialize(deserializer)?;
        keys.merge_legacy_alt_keys();
        Ok(keys)
    }

    fn merge_legacy_alt_keys(&mut self) {
        merge(&mut self.quit, &self.quit_alt1);
        merge(&mut self.confirm_in_editor, &self.confirm_in_editor_alt);
        merge(&mut self.diffing_menu, &self.diffing_menu_alt);
        merge(&mut self.prev_item, &self.prev_item_alt);
        merge(&mut self.next_item, &self.next_item_alt);
        merge(&mut self.goto_top, &self.goto_top_alt);
        merge(&mut self.goto_bottom, &self.goto_bottom_alt);
        merge(&mut self.prev_block, &self.prev_block_alt);
        merge(&mut self.next_block, &self.next_block_alt);
        merge(&mut self.prev_block, &self.prev_block_alt2);
        merge(&mut self.next_block, &self.next_block_alt2);
        merge(&mut self.scroll_up_main, &self.scroll_up_main_alt1);
        merge(&mut self.scroll_up_main, &self.scroll_up_main_alt2);
        merge(&mut self.scroll_down_main, &self.scroll_down_main_alt1);
        merge(&mut self.scroll_down_main, &self.scroll_down_main_alt2);
    }
}

fn merge(main: &mut Keybinding, alt: &Keybinding) {
    for key in &alt.0 {
        if !main.0.contains(key) {
            main.0.push(*key);
        }
    }
}

#[derive(Debug, Clone, PartialEq, Deserialize, JsonSchema)]
#[serde(default, rename_all = "camelCase")]
pub struct FilesKeys {
    pub toggle_tree_view: Keybinding,
    pub collapse_all: Keybinding,
    pub expand_all: Keybinding,
    pub commit_changes: Keybinding,
    pub commit_changes_without_hook: Keybinding,
    pub amend_last_commit: Keybinding,
    pub commit_changes_with_editor: Keybinding,
    /// Selects the commit that the uncommitted changes belong to.
    pub find_base_commit_for_fixup: Keybinding,
    pub fetch: Keybinding,
    pub stash_all_changes: Keybinding,
    /// Opens the menu of which changes to stash.
    pub view_stash_options: Keybinding,
    /// Opens the menu of resets and of what to discard in the whole working tree.
    pub view_reset_options: Keybinding,
    /// Resolves a conflicted file as a whole.
    pub open_merge_options: Keybinding,
    /// Puts every file of a commit in the custom patch, or takes them out.
    pub toggle_staged_all: Keybinding,
    /// Discards every change of the selected file or directory, from the discard menu.
    pub confirm_discard: Keybinding,
    /// Opens the menu of what to copy of the selected file.
    pub copy_file_info_to_clipboard: Keybinding,
    /// Has git ignore the selected file or directory.
    pub ignore_file: Keybinding,
    /// Shows only the files with a status, such as staged.
    pub open_status_filter: Keybinding,
}

impl Default for FilesKeys {
    fn default() -> Self {
        Self {
            toggle_tree_view: keys(&["`"]),
            collapse_all: keys(&["-"]),
            expand_all: keys(&["="]),
            commit_changes: keys(&["c"]),
            commit_changes_without_hook: keys(&["w"]),
            amend_last_commit: keys(&["A"]),
            commit_changes_with_editor: keys(&["C"]),
            find_base_commit_for_fixup: keys(&["<ctrl+f>"]),
            fetch: keys(&["f"]),
            stash_all_changes: keys(&["s"]),
            view_stash_options: keys(&["S"]),
            view_reset_options: keys(&["D"]),
            open_merge_options: keys(&["M"]),
            toggle_staged_all: keys(&["a"]),
            confirm_discard: keys(&["x"]),
            ignore_file: keys(&["i"]),
            copy_file_info_to_clipboard: keys(&["y"]),
            open_status_filter: keys(&["<ctrl+b>"]),
        }
    }
}

/// lazygit's `keybinding.branches`.
#[derive(Debug, Clone, PartialEq, Deserialize, JsonSchema)]
#[serde(default, rename_all = "camelCase")]
pub struct BranchesKeys {
    pub checkout_branch_by_name: Keybinding,
    pub checkout_previous_branch: Keybinding,
    /// Checks out the selected branch, discarding the changes to tracked files.
    pub force_checkout_branch: Keybinding,
    /// Moves the commits not yet pushed to a new branch.
    pub move_commits_to_new_branch: Keybinding,
    pub rename_branch: Keybinding,
    pub push_tag: Keybinding,
    pub fetch_remote: Keybinding,
    pub fast_forward: Keybinding,
    pub rebase_branch: Keybinding,
    pub merge_into_current_branch: Keybinding,
    /// Offers the selected branch's upstream options, or makes a remote branch the upstream of the
    /// checked-out one.
    pub set_upstream: Keybinding,
    pub create_pull_request: Keybinding,
    pub view_pull_request_options: Keybinding,
    #[serde(rename = "copyPullRequestURL")]
    pub copy_pull_request_url: Keybinding,
    /// Opens the selected branch's pull request, fetched from GitHub.
    pub open_pull_request_in_browser: Keybinding,
    pub submit_review: Keybinding,
    pub merge_pull_request: Keybinding,
    /// Puts the selected pull request in a GitHub stack with those that it builds on.
    pub stack_pull_request: Keybinding,
    /// Chooses the remote whose repository pull requests go into.
    pub select_base_repository: Keybinding,
    /// Selects the next file of a pull request that the user has yet to view.
    pub next_unviewed_file: Keybinding,
    /// Chooses which changes of a pull request to show, such as those since a commit.
    pub show_changes_since: Keybinding,
}

impl Default for BranchesKeys {
    fn default() -> Self {
        Self {
            checkout_branch_by_name: keys(&["c"]),
            checkout_previous_branch: keys(&["-"]),
            force_checkout_branch: keys(&["F"]),
            move_commits_to_new_branch: keys(&["N"]),
            rename_branch: keys(&["R"]),
            push_tag: keys(&["P"]),
            fetch_remote: keys(&["f"]),
            fast_forward: keys(&["f"]),
            rebase_branch: keys(&["r"]),
            merge_into_current_branch: keys(&["M"]),
            set_upstream: keys(&["u"]),
            create_pull_request: keys(&["o"]),
            view_pull_request_options: keys(&["O"]),
            copy_pull_request_url: keys(&["<ctrl+y>"]),
            open_pull_request_in_browser: keys(&["G"]),
            submit_review: keys(&["S"]),
            merge_pull_request: keys(&["m"]),
            stack_pull_request: keys(&["s"]),
            select_base_repository: keys(&["b"]),
            next_unviewed_file: keys(&["u"]),
            show_changes_since: keys(&["W"]),
        }
    }
}

/// lazygit's `keybinding.commits`.
#[derive(Debug, Clone, PartialEq, Deserialize, JsonSchema)]
#[serde(default, rename_all = "camelCase")]
pub struct CommitsKeys {
    pub checkout_commit: Keybinding,
    /// Opens the menu of what to copy of the selected commit.
    pub copy_commit_attribute_to_clipboard: Keybinding,
    pub tag_commit: Keybinding,
    pub squash_down: Keybinding,
    pub mark_commit_as_fixup: Keybinding,
    /// Marks a todo of the rebase under way to be picked.
    pub pick_commit: Keybinding,
    pub rename_commit: Keybinding,
    pub rename_commit_with_editor: Keybinding,
    /// Chooses whose message a fixup todo of the rebase under way keeps.
    pub set_fixup_message: Keybinding,
    pub create_fixup_commit: Keybinding,
    /// Melds the `fixup!` commits above into theirs.
    pub squash_above_commits: Keybinding,
    pub move_down_commit: Keybinding,
    pub move_up_commit: Keybinding,
    /// Amends the staged changes into the selected commit.
    pub amend_to_commit: Keybinding,
    pub start_interactive_rebase: Keybinding,
    /// Marks the commit that the next rebase onto a branch leaves behind, with those below it.
    pub mark_commit_as_base_for_rebase: Keybinding,
    /// Copies the selected commits, or uncopies them, to paste with `paste_commits`.
    pub cherry_pick_copy: Keybinding,
    /// Cherry-picks the copied commits onto the checked-out branch.
    pub paste_commits: Keybinding,
    pub reset_cherry_pick: Keybinding,
    pub revert_commit: Keybinding,
    /// Resets to what is selected, or in the files panel, to the upstream.
    pub view_reset_options: Keybinding,
    /// Opens the amend attribute menu.
    pub reset_commit_author: Keybinding,
    /// Opens the checked-out branch's pull request, fetched from GitHub.
    pub open_pull_request_in_browser: Keybinding,
    /// Opens the selected commit's page on the hosting service.
    pub open_in_browser: Keybinding,
    /// Opens the menu of how the commits are listed.
    pub open_log_menu: Keybinding,
    /// Opens the menu that starts a bisect, marks commits and ends it.
    pub view_bisect_options: Keybinding,
}

impl Default for CommitsKeys {
    fn default() -> Self {
        Self {
            checkout_commit: keys(&["<space>"]),
            copy_commit_attribute_to_clipboard: keys(&["y"]),
            tag_commit: keys(&["T"]),
            squash_down: keys(&["s"]),
            mark_commit_as_fixup: keys(&["f"]),
            pick_commit: keys(&["p"]),
            rename_commit: keys(&["r"]),
            rename_commit_with_editor: keys(&["R"]),
            set_fixup_message: keys(&["c"]),
            create_fixup_commit: keys(&["F"]),
            squash_above_commits: keys(&["S"]),
            move_down_commit: keys(&["<ctrl+j>", "<alt-down>"]),
            move_up_commit: keys(&["<ctrl+k>", "<alt-up>"]),
            amend_to_commit: keys(&["A"]),
            start_interactive_rebase: keys(&["i"]),
            mark_commit_as_base_for_rebase: keys(&["B"]),
            cherry_pick_copy: keys(&["C"]),
            paste_commits: keys(&["V"]),
            reset_cherry_pick: keys(&["<ctrl+r>"]),
            revert_commit: keys(&["t"]),
            view_reset_options: keys(&["g"]),
            reset_commit_author: keys(&["a"]),
            open_pull_request_in_browser: keys(&["G"]),
            open_in_browser: keys(&["o"]),
            open_log_menu: keys(&["<ctrl+l>"]),
            view_bisect_options: keys(&["b"]),
        }
    }
}

/// lazygit's `keybinding.commitMessage`, of the commit message popup.
#[derive(Debug, Clone, PartialEq, Deserialize, JsonSchema)]
#[serde(default, rename_all = "camelCase")]
pub struct CommitMessageKeys {
    /// Opens the menu of what to do with the message typed.
    pub commit_menu: Keybinding,
}

impl Default for CommitMessageKeys {
    fn default() -> Self {
        Self {
            commit_menu: keys(&["<ctrl+o>"]),
        }
    }
}

/// lazygit's `keybinding.commitFiles`.
#[derive(Debug, Clone, PartialEq, Deserialize, JsonSchema)]
#[serde(default, rename_all = "camelCase")]
pub struct CommitFilesKeys {
    pub checkout_commit_file: Keybinding,
}

impl Default for CommitFilesKeys {
    fn default() -> Self {
        Self {
            checkout_commit_file: keys(&["c"]),
        }
    }
}

/// lazygit's `keybinding.stash`.
#[derive(Debug, Clone, PartialEq, Deserialize, JsonSchema)]
#[serde(default, rename_all = "camelCase")]
pub struct StashKeys {
    pub pop_stash: Keybinding,
    pub rename_stash: Keybinding,
}

impl Default for StashKeys {
    fn default() -> Self {
        Self {
            pop_stash: keys(&["g"]),
            rename_stash: keys(&["r"]),
        }
    }
}

/// lazygit's `keybinding.main`: keys of the diff panes.
#[derive(Debug, Clone, PartialEq, Deserialize, JsonSchema)]
#[serde(default, rename_all = "camelCase")]
pub struct MainKeys {
    pub prev_hunk: Keybinding,
    pub next_hunk: Keybinding,
    /// To the previous or next file of a diff of several.
    pub prev_file: Keybinding,
    pub next_file: Keybinding,
    pub toggle_select_hunk: Keybinding,
    pub stage_entity: Keybinding,
    pub stage_change_unit: Keybinding,
    pub show_consumers: Keybinding,
    /// Comments on the selected lines: to a coding agent, or in the review of a pull request.
    pub comment: Keybinding,
    /// Gives a comment written for a review to a coding agent instead.
    pub send_to_agent: Keybinding,
    /// Keeps both sides of the selected conflict.
    pub pick_both_hunks: Keybinding,
}

impl Default for MainKeys {
    fn default() -> Self {
        Self {
            prev_hunk: keys(&["<left>", "h"]),
            next_hunk: keys(&["<right>", "l"]),
            prev_file: keys(&["N"]),
            next_file: keys(&["n"]),
            toggle_select_hunk: keys(&["a"]),
            stage_entity: keys(&["s"]),
            stage_change_unit: keys(&["u"]),
            show_consumers: keys(&["i"]),
            comment: keys(&["t"]),
            send_to_agent: keys(&["<ctrl+t>"]),
            pick_both_hunks: keys(&["b"]),
        }
    }
}

/// The keys bound to an action: lazygit takes one label or a list of them, and `<disabled>`
/// for none.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Keybinding(pub Vec<Key>);

impl Keybinding {
    pub fn contains(&self, key: &Key) -> bool {
        self.0.contains(key)
    }

    /// All of its keys, as lazygit's `Keybinding.String` joins them.
    pub fn all(&self) -> String {
        let labels: Vec<String> = self.0.iter().map(ToString::to_string).collect();
        labels.join(" or ")
    }

    /// The key to show in hints, if any is bound.
    pub fn first(&self) -> Option<&Key> {
        self.0.first()
    }
}

/// What keys do in a popup, in a word or few, such as `cancel`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyOption {
    pub does: &'static str,
    pub keys: Keybinding,
}

/// The defaults are all valid labels, so none is lost.
pub(crate) fn keys(labels: &[&str]) -> Keybinding {
    Keybinding(
        labels
            .iter()
            .filter_map(|label| Key::parse(label))
            .collect(),
    )
}

impl<'de> Deserialize<'de> for Keybinding {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_any(LabelsVisitor)
    }
}

impl JsonSchema for Keybinding {
    fn schema_name() -> Cow<'static, str> {
        "Keybinding".into()
    }

    fn json_schema(_: &mut SchemaGenerator) -> Schema {
        let label = json_schema!({ "type": ["string", "integer"] });
        json_schema!({
            "description": "A key such as `q` or `<ctrl+s>`, a list of keys, or `<disabled>`.",
            "anyOf": [label, { "type": "array", "items": label }]
        })
    }
}

/// A label, or a list of them. Like lazygit's YAML parser, an unquoted number such as `1` is a
/// label too.
struct LabelsVisitor;

impl<'de> Visitor<'de> for LabelsVisitor {
    type Value = Keybinding;

    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("a key, or a list of keys")
    }

    fn visit_str<E: serde::de::Error>(self, label: &str) -> Result<Self::Value, E> {
        if label.is_empty() || label == "<disabled>" {
            return Ok(Keybinding::default());
        }
        let key =
            Key::parse(label).ok_or_else(|| E::custom(format!("unrecognised key {label:?}")))?;
        Ok(Keybinding(vec![key]))
    }

    fn visit_u64<E: serde::de::Error>(self, number: u64) -> Result<Self::Value, E> {
        self.visit_str(&number.to_string())
    }

    fn visit_i64<E: serde::de::Error>(self, number: i64) -> Result<Self::Value, E> {
        self.visit_str(&number.to_string())
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut items: A) -> Result<Self::Value, A::Error> {
        let mut keys = Vec::new();
        while let Some(Keybinding(label)) = items.next_element()? {
            keys.extend(label);
        }
        Ok(Keybinding(keys))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Key {
    pub code: KeyCode,
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub meta: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum KeyCode {
    Char(char),
    F(u8),
    Insert,
    Delete,
    Home,
    End,
    PageUp,
    PageDown,
    Up,
    Down,
    Left,
    Right,
    Tab,
    BackTab,
    Enter,
    Esc,
    Backspace,
}

const NAMED_KEYS: [(&str, KeyCode); 15] = [
    ("insert", KeyCode::Insert),
    ("delete", KeyCode::Delete),
    ("home", KeyCode::Home),
    ("end", KeyCode::End),
    ("pgup", KeyCode::PageUp),
    ("pgdown", KeyCode::PageDown),
    ("up", KeyCode::Up),
    ("down", KeyCode::Down),
    ("left", KeyCode::Left),
    ("right", KeyCode::Right),
    ("tab", KeyCode::Tab),
    ("backtab", KeyCode::BackTab),
    ("enter", KeyCode::Enter),
    ("esc", KeyCode::Esc),
    ("backspace", KeyCode::Backspace),
];

impl Key {
    pub const fn new(code: KeyCode) -> Self {
        Self {
            code,
            ctrl: false,
            alt: false,
            shift: false,
            meta: false,
        }
    }

    /// Whether it types a character into a text field.
    pub fn types_text(&self) -> bool {
        matches!(self.code, KeyCode::Char(_)) && !self.ctrl && !self.alt && !self.meta
    }

    /// Parses a label as lazygit's `KeyFromLabel` does: `q`, `<enter>`, `<ctrl+c>` or `<c-c>`.
    pub fn parse(label: &str) -> Option<Key> {
        let mut rest = label
            .strip_prefix('<')
            .and_then(|label| label.strip_suffix('>'))
            .unwrap_or(label);
        let mut key = Key::new(KeyCode::Char(' '));
        // A bare `-` or `+` is the key itself, even after modifiers, as in `<c-->`.
        while rest != "-" && rest != "+" {
            let Some(separator) = rest.find(['-', '+']) else {
                break;
            };
            let modifier = match &rest[..separator] {
                "s" | "shift" => &mut key.shift,
                "c" | "ctrl" => &mut key.ctrl,
                "a" | "alt" => &mut key.alt,
                "m" | "meta" => &mut key.meta,
                _ => return None,
            };
            if *modifier {
                return None;
            }
            *modifier = true;
            rest = &rest[separator + 1..];
        }
        let modified = key.ctrl || key.alt || key.shift || key.meta;
        let shift_only = key.shift && !key.ctrl && !key.alt && !key.meta;
        key.code = match rest {
            "space" => KeyCode::Char(' '),
            "minus" | "plus" if shift_only => return None,
            "minus" => KeyCode::Char('-'),
            "plus" => KeyCode::Char('+'),
            _ => {
                if let Some(&(_, code)) = NAMED_KEYS.iter().find(|(name, _)| *name == rest) {
                    code
                } else if let Some(number) = rest.strip_prefix('f').and_then(|n| n.parse().ok())
                    && (1..=12).contains(&number)
                {
                    KeyCode::F(number)
                } else {
                    let mut chars = rest.chars();
                    let (Some(character), None) = (chars.next(), chars.next()) else {
                        return None;
                    };
                    // Terminals fold shift into a character (shift+a arrives as `A`), and send
                    // ctrl+a and ctrl+A alike, so neither could ever be pressed.
                    if shift_only || (modified && character.is_ascii_uppercase()) {
                        return None;
                    }
                    KeyCode::Char(character)
                }
            }
        };
        Some(key)
    }
}

/// The label lazygit's `LabelForKey` gives, for hints.
impl fmt::Display for Key {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut label = String::new();
        for (on, modifier) in [
            (self.ctrl, "ctrl+"),
            (self.alt, "alt+"),
            (self.shift, "shift+"),
            (self.meta, "meta+"),
        ] {
            if on {
                label += modifier;
            }
        }
        let modified = !label.is_empty();
        match self.code {
            KeyCode::Char(' ') => label += "space",
            KeyCode::Char('-') if modified => label += "minus",
            KeyCode::Char('+') if modified => label += "plus",
            KeyCode::Char(character) => label.push(character),
            KeyCode::F(number) => label += &format!("f{number}"),
            code => {
                let name = NAMED_KEYS
                    .iter()
                    .find(|&&(_, named)| named == code)
                    .map_or("unknown", |(name, _)| name);
                label += name;
            }
        }
        if label.chars().count() > 1 {
            write!(f, "<{label}>")
        } else {
            f.write_str(&label)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::Result;
    use pretty_assertions::assert_eq;

    fn parse(yaml: &str) -> Result<poorgit_config::Loaded<Keybindings>> {
        poorgit_config::parse(yaml)
    }

    fn char_key(character: char) -> Key {
        Key::new(KeyCode::Char(character))
    }

    /// The schema is generated here, where the keybindings are known. Run with `UPDATE_DOCS=1`
    /// to write it after changing a setting.
    #[test]
    fn documents_the_config_schema() -> Result<()> {
        let schema = poorgit_config::json_schema::<Keybindings>();
        let generated = serde_json::to_string_pretty(&schema)? + "\n";
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../docs-site/static/schema/config.json"
        );
        if std::env::var_os("UPDATE_DOCS").is_some() {
            std::fs::write(path, generated)?;
        } else {
            let published = std::fs::read_to_string(path).unwrap_or_default();
            assert!(published == generated, "run with UPDATE_DOCS=1");
        }
        Ok(())
    }

    #[test]
    fn parses_lazygits_key_labels() {
        let ctrl = |code| Key {
            ctrl: true,
            ..Key::new(code)
        };
        let cases = [
            ("q", Some(char_key('q'))),
            ("Q", Some(char_key('Q'))),
            ("<enter>", Some(Key::new(KeyCode::Enter))),
            ("<pgdown>", Some(Key::new(KeyCode::PageDown))),
            ("<f5>", Some(Key::new(KeyCode::F(5)))),
            ("<space>", Some(char_key(' '))),
            ("<ctrl+c>", Some(ctrl(KeyCode::Char('c')))),
            ("<c-c>", Some(ctrl(KeyCode::Char('c')))),
            ("<c-minus>", Some(ctrl(KeyCode::Char('-')))),
            ("<c-->", Some(ctrl(KeyCode::Char('-')))),
            ("-", Some(char_key('-'))),
            (
                "<a-s-x>",
                Some(Key {
                    alt: true,
                    shift: true,
                    ..char_key('x')
                }),
            ),
            ("<s-a>", None),
            ("<c-A>", None),
            ("<c-c-x>", None),
            ("<hyper-x>", None),
            ("<notakey>", None),
            ("<f13>", None),
        ];
        for (label, expected) in cases {
            assert_eq!(Key::parse(label), expected, "{label}");
        }
    }

    #[test]
    fn labels_keys_as_lazygit_does() {
        for label in [
            "q",
            "<enter>",
            "<ctrl+c>",
            "<space>",
            "<ctrl+minus>",
            "<f5>",
            "`",
        ] {
            assert_eq!(
                Key::parse(label).map(|key| key.to_string()),
                Some(label.into())
            );
        }
        assert_eq!(
            Key::parse("<c-c>").map(|key| key.to_string()),
            Some("<ctrl+c>".into())
        );
    }

    #[test]
    fn folds_alt_keys_into_their_main_key() -> Result<()> {
        let loaded = parse("keybinding:\n  universal:\n    prevItem-alt: p\n")?;
        assert_eq!(
            loaded.config.keybinding.universal.prev_item,
            keys(&["<up>", "p"])
        );
        Ok(())
    }

    #[test]
    fn rejects_an_unrecognised_key() {
        let error = parse("keybinding:\n  universal:\n    quit: <notakey>\n")
            .map(|_| ())
            .unwrap_err();
        assert!(
            format!("{error:#}").contains("unrecognised key"),
            "{error:#}"
        );
    }

    #[test]
    fn reads_lazygits_key_names() -> Result<()> {
        let loaded = parse(
            "keybinding:\n  universal:\n    quit: Q\n    nextItem: [n, <c-n>]\n    jumpToBlock: [1, \"2\"]\n    refresh: <disabled>\n  \
             main:\n    toggleSelectHunk: A\n  \
             files:\n    toggleTreeView: t\n  \
             branches:\n    copyPullRequestURL: Y\n",
        )?;
        let config = loaded.config;
        let universal = &config.keybinding.universal;
        assert_eq!(
            universal.quit,
            keys(&["Q", "<ctrl+c>"]),
            "quit-alt1 still applies"
        );
        assert_eq!(universal.next_item, keys(&["n", "<ctrl+n>", "j"]));
        assert_eq!(universal.refresh, Keybinding::default());
        assert_eq!(universal.jump_to_block, [keys(&["1"]), keys(&["2"])]);
        assert_eq!(config.keybinding.files.toggle_tree_view, keys(&["t"]));
        assert_eq!(config.keybinding.main.toggle_select_hunk, keys(&["A"]));
        assert_eq!(
            config.keybinding.branches.copy_pull_request_url,
            keys(&["Y"])
        );
        assert_eq!(loaded.unknown_keys, []);
        Ok(())
    }

    #[test]
    fn defaults_to_lazygits_keys() -> Result<()> {
        let config = parse("")?.config;
        let universal = &config.keybinding.universal;
        assert_eq!(universal.quit, keys(&["q", "<ctrl+c>"]));
        assert_eq!(universal.next_item, keys(&["<down>", "j"]));
        assert_eq!(universal.goto_top, keys(&["<", "<home>"]));
        assert_eq!(universal.goto_bottom, keys(&[">", "<end>"]));
        assert_eq!(universal.next_block, keys(&["<right>", "l", "<tab>"]));
        assert_eq!(
            universal.scroll_down_main,
            keys(&["<pgdown>", "J", "<ctrl+d>"])
        );
        assert_eq!(universal.return_, keys(&["<esc>"]));
        assert_eq!(universal.toggle_panel, keys(&["<tab>"]));
        assert_eq!(universal.select, keys(&["<space>"]));
        assert_eq!(universal.range_select_down, keys(&["<shift+down>"]));
        assert_eq!(config.keybinding.main.next_hunk, keys(&["<right>", "l"]));
        assert_eq!(universal.cycle_diff_renderers_reverse, keys(&["\\"]));
        Ok(())
    }

    #[test]
    fn warns_of_keys_lazygit_does_not_have_either() -> Result<()> {
        let loaded = parse("keybinding:\n  universal:\n    notAKey: x\n")?;
        let unknown_keys: Vec<&str> = (loaded.unknown_keys.iter())
            .map(|key| key.path.as_str())
            .collect();
        assert_eq!(unknown_keys, ["keybinding.universal.notAKey"]);
        Ok(())
    }
}

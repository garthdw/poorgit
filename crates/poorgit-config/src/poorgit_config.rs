use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result};
use serde::de::{SeqAccess, Visitor};
use serde::{Deserialize, Deserializer};

mod app_state;
mod os;
mod theme;

pub use app_state::AppState;
pub use os::{Clipboard, Os, ShellCommand, guess_default_editor, quote, shell_command, user_shell};
pub use theme::{Background, ColorPatterns, Palette, Theme, ThemeConfig};

/// The settings poorgit implements, under lazygit's key names and with its defaults.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Config {
    pub gui: Gui,
    pub git: Git,
    pub os: Os,
    pub refresher: Refresher,
    pub keybinding: Keybindings,
    /// Whether to wait for enter after a command that took the terminal, such as a commit that
    /// signs, so that its output can be read. It waits anyway when the command fails.
    pub prompt_to_return_from_subprocess: bool,
    /// Hosting services by a domain in remote URLs, as `provider:webDomain`.
    pub services: BTreeMap<String, String>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            gui: Gui::default(),
            git: Git::default(),
            os: Os::default(),
            refresher: Refresher::default(),
            keybinding: Keybindings::default(),
            prompt_to_return_from_subprocess: true,
            services: BTreeMap::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Gui {
    pub show_file_tree: bool,
    pub show_root_item_in_file_tree: bool,
    pub file_tree_sort_order: FileTreeSortOrder,
    pub file_tree_sort_case_sensitive: bool,
    /// The side panels' share of the screen's width.
    pub side_panel_width: f64,
    /// Whether the focused side panel is taller than the others, by
    /// `expanded_side_panel_weight`.
    pub expand_focused_side_panel: bool,
    /// The focused side panel's share of the height against the others' 1.
    pub expanded_side_panel_weight: u16,
    /// Whether titles start with the key that focuses them, such as `[1]`.
    pub show_panel_jumps: bool,
    /// Whether a panel's jump key, pressed in the panel, goes to its next tab.
    pub switch_tabs_with_panel_jump_keys: bool,
    /// Whether the command log shows under the diff panes.
    pub show_command_log: bool,
    /// The command log's rows, in a terminal at least 40 rows tall.
    pub command_log_size: u16,
    /// Whether the command log starts with a tip.
    pub show_random_tip: bool,
    /// How many lines the main pane scrolls at a time.
    pub scroll_height: usize,
    /// How many rows stay visible beyond the selection as it steps through a list or diff, under
    /// `margin`.
    pub scroll_off_margin: usize,
    pub scroll_off_behavior: ScrollOffBehavior,
    /// The columns between tab stops in the main pane, for git's own diff and a renderer that
    /// leaves its tabs to the terminal.
    pub tab_width: u16,
    /// Whether clicks and the wheel act on what is under the pointer, at the cost of the
    /// terminal's own selection.
    pub mouse_events: bool,
    /// Whether a diff's lines that are wider than its pane are wrapped, rather than scrolled
    /// sideways.
    pub wrap_lines_in_diff_view: bool,
    /// Whether focusing a diff selects a hunk, a run of changed lines, rather than a line.
    pub use_hunk_mode_in_diff_view: bool,
    /// Whether a file's diff shows its staged and unstaged sides in two panes even when one is
    /// empty.
    pub split_diff: SplitDiff,
    pub main_panel_split_mode: MainPanelSplitMode,
    pub filter_mode: FilterMode,
    pub theme: ThemeConfig,
    /// Whether committing with nothing staged stages everything without asking first.
    pub skip_no_staged_files_warning: bool,
    /// Whether amending the last commit goes ahead without asking first.
    pub skip_amend_warning: bool,
    /// Whether applying a stash entry goes ahead without asking first.
    pub skip_stash_warning: bool,
    /// Whether rewording a commit in the editor goes ahead without asking first.
    pub skip_reword_in_editor_warning: bool,
    /// Whether checking out a branch another worktree has checked out switches to that worktree
    /// without asking first.
    pub skip_switch_worktree_on_checkout_warning: bool,
    /// Whether applying or popping a stash entry focuses the files panel.
    pub switch_to_files_after_stash_apply: bool,
    pub commit_length: CommitLength,
    /// How much of each commit's hash the commits panel shows; at 0 or below, `*` in its place.
    pub commit_hash_length: i32,
    /// The Nerd Fonts version whose icons to show, `None` for none.
    #[serde(deserialize_with = "nerd_fonts_version")]
    pub nerd_fonts_version: Option<NerdFontsVersion>,
    /// lazygit's deprecated way of showing Nerd Fonts 2's icons.
    pub show_icons: bool,
    /// Whether files show icons too, where icons are shown.
    pub show_file_icons: bool,
}

/// A Nerd Fonts major version, whose icons sit at different code points.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NerdFontsVersion {
    V2,
    V3,
}

/// lazygit's `nerdFontsVersion`: `"2"`, `"3"`, or empty for no icons; anything else stops it.
fn nerd_fonts_version<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<Option<NerdFontsVersion>, D::Error> {
    match String::deserialize(deserializer)?.as_str() {
        "" => Ok(None),
        "2" => Ok(Some(NerdFontsVersion::V2)),
        "3" => Ok(Some(NerdFontsVersion::V3)),
        version => Err(serde::de::Error::custom(format!(
            "Unsupported nerdFontVersion {version}"
        ))),
    }
}

impl Gui {
    /// The Nerd Fonts version whose icons to show, as lazygit settles it: `nerdFontsVersion`,
    /// else version 2 for the deprecated `showIcons`.
    pub fn nerd_fonts(&self) -> Option<NerdFontsVersion> {
        self.nerd_fonts_version
            .or(self.show_icons.then_some(NerdFontsVersion::V2))
    }

    /// The rows to keep visible beyond the selection as it steps, unless the view is to jump.
    pub fn scroll_off(&self) -> Option<usize> {
        (self.scroll_off_behavior == ScrollOffBehavior::Margin).then_some(self.scroll_off_margin)
    }
}

impl Default for Gui {
    fn default() -> Self {
        Self {
            show_file_tree: true,
            show_root_item_in_file_tree: true,
            file_tree_sort_order: FileTreeSortOrder::Mixed,
            file_tree_sort_case_sensitive: true,
            side_panel_width: 0.3333,
            expand_focused_side_panel: false,
            expanded_side_panel_weight: 2,
            show_panel_jumps: true,
            switch_tabs_with_panel_jump_keys: false,
            show_command_log: true,
            command_log_size: 8,
            show_random_tip: true,
            scroll_height: 2,
            scroll_off_margin: 2,
            scroll_off_behavior: ScrollOffBehavior::Margin,
            tab_width: 4,
            mouse_events: true,
            split_diff: SplitDiff::Auto,
            main_panel_split_mode: MainPanelSplitMode::Flexible,
            filter_mode: FilterMode::Substring,
            wrap_lines_in_diff_view: true,
            use_hunk_mode_in_diff_view: true,
            theme: ThemeConfig::default(),
            skip_no_staged_files_warning: false,
            skip_amend_warning: false,
            skip_stash_warning: false,
            skip_reword_in_editor_warning: false,
            skip_switch_worktree_on_checkout_warning: false,
            switch_to_files_after_stash_apply: true,
            commit_length: CommitLength::default(),
            commit_hash_length: 8,
            nerd_fonts_version: None,
            show_icons: false,
            show_file_icons: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct CommitLength {
    /// Whether the commit summary's title counts its characters.
    pub show: bool,
}

impl Default for CommitLength {
    fn default() -> Self {
        Self { show: true }
    }
}

/// How a view scrolls as the selection steps towards its edge.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ScrollOffBehavior {
    /// A row at a time, keeping `gui.scrollOffMargin` rows beyond the selection.
    #[default]
    Margin,
    /// By half the view, once the selection leaves it.
    Jump,
}

/// What a filtered list shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum FilterMode {
    /// The items with each word of the filter.
    #[default]
    Substring,
    /// The items with its letters in order, the best match first.
    Fuzzy,
}

/// How the staged and unstaged panes share the main window when both show.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum MainPanelSplitMode {
    /// Side by side where the window is wide or short enough, else stacked.
    #[default]
    Flexible,
    /// Side by side.
    Horizontal,
    /// Stacked.
    Vertical,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SplitDiff {
    /// Only the sides that have changes.
    #[default]
    Auto,
    Always,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum FileTreeSortOrder {
    #[default]
    Mixed,
    FilesFirst,
    FoldersFirst,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Git {
    /// The git to run, by its path or its name on `PATH`, or empty for the one poorgit finds.
    pub path: String,
    /// Whether to refresh every `refresher.refreshInterval` seconds.
    pub auto_refresh: bool,
    /// What draws the main pane's diff, in the order `|` cycles them; git's own diff if none.
    pub diff_renderers: Vec<DiffRenderer>,
    /// The renderer, by its display name, that the focused main pane switches to when the one
    /// being browsed with can't be acted on.
    pub focused_diff_renderer: String,
    /// Lines of context around each hunk.
    pub diff_context_size: u32,
    /// How alike two files must be, in percent, for git to call one a rename of the other.
    pub rename_similarity_threshold: u32,
    pub ignore_whitespace_in_diff_view: bool,
    /// A commit whose summary starts with this skips the hooks.
    pub skip_hook_prefix: String,
    /// Whether emoji codes such as `:rocket:` in commit subjects show as their emoji.
    pub parse_emoji: bool,
    /// The branches a commit on which counts as merged, by local name.
    pub main_branches: Vec<String>,
    /// Whether to fetch every `refresher.fetchInterval` seconds.
    pub auto_fetch: bool,
    /// Whether a refresh stages the files whose conflicts have been resolved.
    pub auto_stage_resolved_conflicts: bool,
    /// Whether a fetch fetches every remote rather than the default one.
    pub fetch_all: bool,
    /// Whether to commit in the background even when git signs commits, which needs the
    /// terminal for a passphrase otherwise.
    pub override_gpg: bool,
    pub merging: Merging,
}

/// lazygit's `git.merging`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Merging {
    /// Extra arguments for `git merge`, such as `--no-ff`.
    pub args: String,
    /// A squash merge's commit message, with `{{selectedRef}}` and `{{currentBranch}}`.
    pub squash_merge_message: String,
}

impl Default for Merging {
    fn default() -> Self {
        Self {
            args: String::new(),
            squash_merge_message: "Squash merge {{selectedRef}} into {{currentBranch}}".into(),
        }
    }
}

impl Default for Git {
    fn default() -> Self {
        Self {
            path: String::new(),
            auto_refresh: true,
            diff_renderers: Vec::new(),
            focused_diff_renderer: String::new(),
            diff_context_size: 3,
            rename_similarity_threshold: 50,
            ignore_whitespace_in_diff_view: false,
            skip_hook_prefix: "WIP".into(),
            parse_emoji: false,
            main_branches: vec!["master".into(), "main".into()],
            auto_fetch: true,
            auto_stage_resolved_conflicts: true,
            fetch_all: true,
            override_gpg: false,
            merging: Merging::default(),
        }
    }
}

/// An entry of lazygit's `git.diffRenderers`, as `docs/diff-renderers.md` describes it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct DiffRenderer {
    #[serde(rename = "type")]
    pub kind: DiffRendererKind,
    pub name: String,
    pub color_arg: ColorArg,
    /// A minijinja template: a `stdinFilter`'s command, or an `extDiff`'s `diff.external`.
    pub command: String,
    /// A `rawGit` renderer's arguments to `git diff`.
    pub args: Vec<String>,
    /// A minijinja template printing the patch that stages an entity, or some of its units.
    pub entity_patch_command: String,
    /// A minijinja template printing, as JSON, what depends on an entity.
    pub consumers_command: String,
}

impl DiffRenderer {
    /// The name shown for it, and that `git.focusedDiffRenderer` refers to it by.
    pub fn display_name(&self) -> &str {
        if !self.name.is_empty() {
            return &self.name;
        }
        match self.kind {
            DiffRendererKind::RawGit => self.args.first().map_or("", String::as_str),
            DiffRendererKind::StdinFilter | DiffRendererKind::ExtDiff => {
                self.command.split_whitespace().next().unwrap_or_default()
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum DiffRendererKind {
    /// Run as `GIT_PAGER`, reading git's diff on stdin.
    #[default]
    StdinFilter,
    /// Run as git's `diff.external`, in place of its own diff.
    ExtDiff,
    /// git's own diff with more arguments.
    RawGit,
}

/// What a `stdinFilter` wants git's `--color` to be.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ColorArg {
    #[default]
    Always,
    Never,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Refresher {
    /// Seconds between refreshes.
    pub refresh_interval: u64,
    /// Seconds between fetches, with `git.autoFetch`.
    pub fetch_interval: u64,
}

impl Default for Refresher {
    fn default() -> Self {
        Self {
            refresh_interval: 10,
            fetch_interval: 60,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Keybindings {
    pub universal: UniversalKeys,
    pub files: FilesKeys,
    pub branches: BranchesKeys,
    pub commits: CommitsKeys,
    pub amend_attribute: AmendAttributeKeys,
    pub commit_files: CommitFilesKeys,
    pub stash: StashKeys,
    pub main: MainKeys,
}

/// lazygit's `keybinding.amendAttribute`, the amend attribute menu's keys.
#[derive(Debug, Clone, PartialEq, Deserialize)]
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

/// lazygit's `keybinding.universal`. The deprecated `-alt` keys are folded into their main key
/// on loading, as lazygit does, so read only the main ones.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default = "UniversalKeys::unmerged", rename_all = "camelCase")]
pub struct UniversalKeys {
    pub quit: Keybinding,
    #[serde(rename = "quit-alt1")]
    quit_alt1: Keybinding,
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
    pub increase_context_in_diff_view: Keybinding,
    pub decrease_context_in_diff_view: Keybinding,
    pub toggle_whitespace_in_diff_view: Keybinding,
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
    /// Filters or searches the focused list or diff.
    pub start_search: Keybinding,
    pub next_match: Keybinding,
    pub prev_match: Keybinding,
    /// Opens the menu of the keys that work where focus is.
    pub option_menu: Keybinding,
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
            increase_context_in_diff_view: keys(&["}"]),
            decrease_context_in_diff_view: keys(&["{"]),
            toggle_whitespace_in_diff_view: keys(&["<ctrl+w>"]),
            scroll_up_main: keys(&["<pgup>"]),
            scroll_down_main: keys(&["<pgdown>"]),
            scroll_up_main_alt1: keys(&["K"]),
            scroll_down_main_alt1: keys(&["J"]),
            scroll_up_main_alt2: keys(&["<ctrl+u>"]),
            scroll_down_main_alt2: keys(&["<ctrl+d>"]),
            scroll_left: keys(&["H"]),
            scroll_right: keys(&["L"]),
            refresh: keys(&["R"]),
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
            start_search: keys(&["/"]),
            next_match: keys(&["n"]),
            prev_match: keys(&["N"]),
            option_menu: keys(&["?"]),
        }
    }

    fn merge_legacy_alt_keys(&mut self) {
        merge(&mut self.quit, &self.quit_alt1);
        merge(&mut self.confirm_in_editor, &self.confirm_in_editor_alt);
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

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct FilesKeys {
    pub toggle_tree_view: Keybinding,
    pub collapse_all: Keybinding,
    pub expand_all: Keybinding,
    pub commit_changes: Keybinding,
    pub commit_changes_without_hook: Keybinding,
    pub amend_last_commit: Keybinding,
    pub commit_changes_with_editor: Keybinding,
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
            fetch: keys(&["f"]),
            stash_all_changes: keys(&["s"]),
            view_stash_options: keys(&["S"]),
            view_reset_options: keys(&["D"]),
            open_merge_options: keys(&["M"]),
            toggle_staged_all: keys(&["a"]),
            confirm_discard: keys(&["x"]),
        }
    }
}

/// lazygit's `keybinding.branches`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct BranchesKeys {
    pub checkout_branch_by_name: Keybinding,
    pub checkout_previous_branch: Keybinding,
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
}

impl Default for BranchesKeys {
    fn default() -> Self {
        Self {
            checkout_branch_by_name: keys(&["c"]),
            checkout_previous_branch: keys(&["-"]),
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
        }
    }
}

/// lazygit's `keybinding.commits`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct CommitsKeys {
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
}

impl Default for CommitsKeys {
    fn default() -> Self {
        Self {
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
        }
    }
}

/// lazygit's `keybinding.commitFiles`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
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
#[derive(Debug, Clone, PartialEq, Deserialize)]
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
#[derive(Debug, Clone, PartialEq, Deserialize)]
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

    /// The key to show in hints, if any is bound.
    pub fn first(&self) -> Option<&Key> {
        self.0.first()
    }
}

/// The defaults are all valid labels, so none is lost.
fn keys(labels: &[&str]) -> Keybinding {
    Keybinding(
        labels
            .iter()
            .filter_map(|label| Key::parse(label))
            .collect(),
    )
}

impl<'de> Deserialize<'de> for Keybinding {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let labels = deserializer.deserialize_any(LabelsVisitor)?;
        labels
            .iter()
            .filter(|label| !label.is_empty() && *label != "<disabled>")
            .map(|label| {
                Key::parse(label)
                    .ok_or_else(|| serde::de::Error::custom(format!("unrecognised key {label:?}")))
            })
            .collect::<Result<_, _>>()
            .map(Keybinding)
    }
}

/// A label, or a list of them. Like lazygit's YAML parser, an unquoted number such as `1` is a
/// label too.
struct LabelsVisitor;

impl<'de> Visitor<'de> for LabelsVisitor {
    type Value = Vec<String>;

    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("a key, or a list of keys")
    }

    fn visit_str<E: serde::de::Error>(self, label: &str) -> Result<Self::Value, E> {
        Ok(vec![label.to_owned()])
    }

    fn visit_u64<E: serde::de::Error>(self, number: u64) -> Result<Self::Value, E> {
        Ok(vec![number.to_string()])
    }

    fn visit_i64<E: serde::de::Error>(self, number: i64) -> Result<Self::Value, E> {
        Ok(vec![number.to_string()])
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut items: A) -> Result<Self::Value, A::Error> {
        let mut labels = Vec::new();
        while let Some(Label(label)) = items.next_element()? {
            labels.push(label);
        }
        Ok(labels)
    }
}

struct Label(String);

impl<'de> Deserialize<'de> for Label {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct LabelVisitor;

        impl Visitor<'_> for LabelVisitor {
            type Value = String;

            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("a key")
            }

            fn visit_str<E: serde::de::Error>(self, label: &str) -> Result<Self::Value, E> {
                Ok(label.to_owned())
            }

            fn visit_u64<E: serde::de::Error>(self, number: u64) -> Result<Self::Value, E> {
                Ok(number.to_string())
            }

            fn visit_i64<E: serde::de::Error>(self, number: i64) -> Result<Self::Value, E> {
                Ok(number.to_string())
            }
        }

        deserializer.deserialize_any(LabelVisitor).map(Label)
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
    pub fn new(code: KeyCode) -> Self {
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

/// A loaded config, with what it held that poorgit doesn't know.
#[derive(Debug, Default)]
pub struct Loaded {
    pub config: Config,
    /// Settings neither poorgit nor lazygit has, such as misspellings. lazygit settings poorgit
    /// doesn't implement yet aren't among them, so a config copied from lazygit loads quietly.
    pub unknown_keys: Vec<String>,
}

/// `config.yml` in `config_dir`, or without one in poorgit's directory under `$XDG_CONFIG_HOME` or
/// the platform's config directory, as lazygit finds its own.
pub fn config_path(config_dir: Option<&Path>) -> Option<PathBuf> {
    if let Some(dir) = config_dir {
        return Some(dir.join("config.yml"));
    }
    let config_home = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|home| !home.is_empty())
        .map(PathBuf::from)
        .or_else(dirs::config_dir)?;
    Some(config_home.join("poorgit").join("config.yml"))
}

/// Reads `path`, falling back to the defaults where it is missing or says nothing.
pub fn load(path: &Path) -> Result<Loaded> {
    let yaml = match std::fs::read_to_string(path) {
        Ok(yaml) => yaml,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(error) => return Err(error).with_context(|| format!("reading {}", path.display())),
    };
    parse(&yaml).with_context(|| format!("reading {}", path.display()))
}

/// Every setting lazygit has, as dotted paths, from `scripts/lazygit-settings.sh`.
const LAZYGIT_SETTINGS: &str = include_str!("lazygit_settings.txt");

/// serde_ignored writes a list item's index as a segment, which the list writes as `*`, and an
/// `Option`'s contents under a `?` segment, which the list leaves out.
fn is_lazygit_setting(path: &str) -> bool {
    let path = path
        .split('.')
        .filter(|segment| *segment != "?")
        .map(|segment| {
            if !segment.is_empty() && segment.bytes().all(|byte| byte.is_ascii_digit()) {
                "*"
            } else {
                segment
            }
        })
        .collect::<Vec<_>>()
        .join(".");
    LAZYGIT_SETTINGS.lines().any(|setting| setting == path)
}

fn parse(yaml: &str) -> Result<Loaded> {
    let mut unknown_keys = Vec::new();
    let mut config: Config = if yaml.trim().is_empty() {
        Config::default()
    } else {
        // lazygit reads YAML 1.2, where `n` and `yes` are strings, not booleans.
        let mut options = serde_saphyr::Options::default();
        options.strict_booleans = true;
        serde_saphyr::with_deserializer_from_str_with_options(yaml, options, |deserializer| {
            serde_ignored::deserialize(deserializer, |path| {
                let path = path.to_string();
                if !is_lazygit_setting(&path) {
                    unknown_keys.push(path);
                }
            })
        })?
    };
    config.keybinding.universal.merge_legacy_alt_keys();
    Ok(Loaded {
        config,
        unknown_keys,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    fn char_key(character: char) -> Key {
        Key::new(KeyCode::Char(character))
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
    fn reads_branch_color_patterns_in_the_order_written() -> Result<()> {
        let loaded = parse(
            "gui:\n  theme:\n    branchColorPatterns:\n      main: \"#ff5ea0\"\n      \"^feat/\": magenta\n      \"^bug/\": \"#ff6e5e\"\n",
        )?;
        assert_eq!(loaded.unknown_keys, Vec::<String>::new());
        let styles: Vec<(&str, ratatui::style::Style)> = loaded
            .config
            .gui
            .theme
            .branch_color_patterns
            .styles()
            .collect();
        let fg = |color| ratatui::style::Style::new().fg(color);
        assert_eq!(
            styles,
            [
                ("main", fg(ratatui::style::Color::from_u32(0xff5ea0))),
                ("^feat/", fg(ratatui::style::Color::Magenta)),
                ("^bug/", fg(ratatui::style::Color::from_u32(0xff6e5e)))
            ]
        );
        Ok(())
    }

    #[test]
    fn defaults_to_lazygits_settings() -> Result<()> {
        let loaded = parse("")?;
        let config = loaded.config;
        assert_eq!(config.gui, Gui::default());
        assert_eq!(config.refresher.refresh_interval, 10);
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
    fn reads_lazygits_key_names() -> Result<()> {
        let loaded = parse(
            "gui:\n  showFileTree: false\n  fileTreeSortOrder: foldersFirst\n  sidePanelWidth: 0.25\n  showPanelJumps: false\n  mainPanelSplitMode: horizontal\n  splitDiff: always\n  useHunkModeInDiffView: false\n  wrapLinesInDiffView: false\n  scrollOffMargin: 4\n\
             refresher:\n  refreshInterval: 3\n\
             keybinding:\n  universal:\n    quit: Q\n    nextItem: [n, <c-n>]\n    jumpToBlock: [1, \"2\"]\n    refresh: <disabled>\n  \
             main:\n    toggleSelectHunk: A\n  \
             files:\n    toggleTreeView: t\n  \
             branches:\n    copyPullRequestURL: Y\n",
        )?;
        let config = loaded.config;
        assert!(!config.gui.show_file_tree);
        assert_eq!(
            config.gui.file_tree_sort_order,
            FileTreeSortOrder::FoldersFirst
        );
        assert_eq!(config.gui.side_panel_width, 0.25);
        assert!(!config.gui.show_panel_jumps);
        assert_eq!(
            config.gui.main_panel_split_mode,
            MainPanelSplitMode::Horizontal
        );
        assert_eq!(config.gui.split_diff, SplitDiff::Always);
        assert!(!config.gui.use_hunk_mode_in_diff_view);
        assert!(!config.gui.wrap_lines_in_diff_view);
        assert_eq!(config.gui.scroll_off(), Some(4));
        let jump = parse("gui:\n  scrollOffBehavior: jump\n")?.config;
        assert_eq!(jump.gui.scroll_off(), None);
        assert_eq!(config.refresher.refresh_interval, 3);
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
        assert_eq!(loaded.unknown_keys, Vec::<String>::new());
        Ok(())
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
    fn reads_diff_renderers() -> Result<()> {
        let loaded = parse(
            "git:\n  diffRenderers:\n    - command: delta --{{ colorScheme }}\n      \
             entityPatchCommand: semdiff patch\n      consumersCommand: semdiff impact\n    - type: extDiff\n      command: difft\n    \
             - type: rawGit\n      args: [--color-words]\n      colorArg: never\n      typo: 1\n",
        )?;
        let renderers = &loaded.config.git.diff_renderers;
        assert_eq!(renderers.len(), 3);
        assert_eq!(renderers[0].kind, DiffRendererKind::StdinFilter);
        assert_eq!(renderers[0].display_name(), "delta");
        assert_eq!(renderers[1].kind, DiffRendererKind::ExtDiff);
        assert_eq!(renderers[2].display_name(), "--color-words");
        assert_eq!(renderers[2].color_arg, ColorArg::Never);
        assert_eq!(renderers[0].entity_patch_command, "semdiff patch");
        assert_eq!(renderers[0].consumers_command, "semdiff impact");
        assert_eq!(loaded.unknown_keys, ["git.diffRenderers.2.typo"]);
        Ok(())
    }

    #[test]
    fn rejects_an_unknown_renderer_type() {
        assert!(parse("git:\n  diffRenderers:\n    - type: magic\n").is_err());
    }

    #[test]
    fn reads_the_nerd_fonts_version_as_lazygit_does() -> Result<()> {
        let version = |yaml: &str| -> Result<Option<NerdFontsVersion>> {
            Ok(parse(yaml)?.config.gui.nerd_fonts())
        };
        assert_eq!(version("")?, None);
        assert_eq!(version("gui:\n  nerdFontsVersion: \"\"\n")?, None);
        assert_eq!(
            version("gui:\n  nerdFontsVersion: \"3\"\n")?,
            Some(NerdFontsVersion::V3)
        );
        assert_eq!(
            version("gui:\n  nerdFontsVersion: \"2\"\n")?,
            Some(NerdFontsVersion::V2)
        );
        assert_eq!(
            version("gui:\n  showIcons: true\n")?,
            Some(NerdFontsVersion::V2),
            "the deprecated setting is version 2"
        );
        assert_eq!(
            version("gui:\n  nerdFontsVersion: \"3\"\n  showIcons: true\n")?,
            Some(NerdFontsVersion::V3)
        );
        let error = parse("gui:\n  nerdFontsVersion: \"4\"\n")
            .map(|_| ())
            .unwrap_err();
        assert!(
            format!("{error:#}").contains("Unsupported nerdFontVersion 4"),
            "{error:#}"
        );
        Ok(())
    }

    #[test]
    fn warns_of_settings_lazygit_does_not_have_either() -> Result<()> {
        let loaded = parse(
            "gui:\n  nerdFontsVersion: \"3\"\n  showFileTree: false\n  notASetting: 1\n\
             os:\n  edit: vim\nnonsense: true\n",
        )?;
        assert!(!loaded.config.gui.show_file_tree);
        assert_eq!(loaded.unknown_keys, ["gui.notASetting", "nonsense"]);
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
    fn reads_a_missing_file_as_the_defaults() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let loaded = load(&dir.path().join("config.yml"))?;
        assert_eq!(loaded.config, Config::default());
        Ok(())
    }
}

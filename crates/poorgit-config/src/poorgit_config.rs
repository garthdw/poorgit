use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result};
use schemars::generate::SchemaSettings;
use schemars::transform::RecursiveTransform;
use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde::Deserialize;
use serde::de::{DeserializeOwned, IgnoredAny};
use serde_json::{Value, json};
use serde_saphyr::path_map::PathKey;

mod app_state;
mod os;
mod theme;

pub use app_state::{AppState, add_shell_command};
pub use os::{Os, ShellCommand, guess_default_editor};
pub use theme::{Background, ColorPatterns, ThemeConfig};

/// The settings poorgit implements, under lazygit's key names and with its defaults.
///
/// `keybinding` is the frontend's: the TUI reads lazygit's keys into its own type, and a frontend
/// without keys skips the section.
#[derive(Debug, Clone, PartialEq, Deserialize, JsonSchema)]
#[serde(default, rename_all = "camelCase")]
#[schemars(bound = "K: JsonSchema + Default")]
pub struct Config<K = IgnoredAny> {
    pub gui: Gui,
    pub git: Git,
    pub os: Os,
    pub refresher: Refresher,
    pub keybinding: K,
    /// Whether to wait for enter after a command that took the terminal, such as a commit that
    /// signs, so that its output can be read. It waits anyway when the command fails.
    pub prompt_to_return_from_subprocess: bool,
    /// Hosting services by a domain in remote URLs, as `provider:webDomain`.
    pub services: BTreeMap<String, String>,
    /// What to list beside the coding agents found running, to give a comment on a diff to.
    pub agents: Vec<AgentCommand>,
    /// Optional subsystems that can be turned on or off at runtime.
    pub features: Features,
}

/// Optional subsystems that can be turned on or off at runtime.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(default, rename_all = "camelCase")]
pub struct Features {
    /// Pull request badges and fetching for branches.
    pub pull_requests: bool,
    /// Reviewing open pull requests, reading threads and submitting reviews.
    pub reviews: bool,
    /// Writing comments on a diff and sending them to coding agents.
    pub agents: bool,
    /// Looking up entity consumers via a diff renderer's `consumersCommand`.
    pub consumers: bool,
}

impl Default for Features {
    fn default() -> Self {
        Self {
            pull_requests: true,
            reviews: true,
            agents: true,
            consumers: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, JsonSchema)]
pub struct AgentCommand {
    pub name: String,
    /// Run in the user's shell, with the comment on its stdin.
    pub command: String,
}

impl<K: Default> Default for Config<K> {
    fn default() -> Self {
        Self {
            gui: Gui::default(),
            git: Git::default(),
            os: Os::default(),
            refresher: Refresher::default(),
            keybinding: K::default(),
            prompt_to_return_from_subprocess: true,
            services: BTreeMap::new(),
            agents: Vec::new(),
            features: Features::default(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Deserialize, JsonSchema)]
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
    /// Whether the focused one of two stacked diff panes is taller than the other, by
    /// `expanded_main_pane_weight`.
    pub expand_focused_main_pane: bool,
    /// The focused stacked diff pane's share of the height against the other's 1.
    pub expanded_main_pane_weight: u16,
    /// The screen mode poorgit starts in.
    pub screen_mode: ScreenMode,
    /// What the main pane shows while the status panel has focus.
    pub status_panel_view: StatusPanelView,
    /// Where the focused side panel goes in the half screen mode.
    pub enlarged_side_view_location: EnlargedSideViewLocation,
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
    /// Whether discarding lines of a diff goes ahead without asking first.
    pub skip_discard_change_warning: bool,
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
    /// What the graph beside commits is drawn with.
    pub commit_graph_style: CommitGraphStyle,
    /// The Nerd Fonts version whose icons to show, or empty for none.
    #[serde(deserialize_with = "nerd_fonts_version")]
    #[schemars(schema_with = "nerd_fonts_version_schema")]
    pub nerd_fonts_version: Option<NerdFontsVersion>,
    /// lazygit's deprecated way of showing Nerd Fonts 2's icons.
    pub show_icons: bool,
    /// Whether files show icons too, where icons are shown.
    pub show_file_icons: bool,
}

/// What the graph beside commits is drawn with.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum CommitGraphStyle {
    /// Detailed in a terminal known to draw its symbols, and classic in any other.
    #[default]
    Auto,
    /// Box drawing characters, which every font has.
    Classic,
    /// Symbols that show where each line goes where lines meet. They take a terminal or a font that
    /// has U+F5D0 to U+F60D.
    Detailed,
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

fn nerd_fonts_version_schema(_: &mut SchemaGenerator) -> Schema {
    json_schema!({ "type": "string", "enum": ["", "2", "3"] })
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
            expand_focused_main_pane: true,
            expanded_main_pane_weight: 2,
            screen_mode: ScreenMode::Normal,
            status_panel_view: StatusPanelView::default(),
            enlarged_side_view_location: EnlargedSideViewLocation::Left,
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
            skip_discard_change_warning: false,
            skip_stash_warning: false,
            skip_reword_in_editor_warning: false,
            skip_switch_worktree_on_checkout_warning: false,
            switch_to_files_after_stash_apply: true,
            commit_length: CommitLength::default(),
            commit_hash_length: 8,
            commit_graph_style: CommitGraphStyle::default(),
            nerd_fonts_version: None,
            show_icons: false,
            show_file_icons: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Deserialize, JsonSchema)]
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
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum ScrollOffBehavior {
    /// A row at a time, keeping `gui.scrollOffMargin` rows beyond the selection.
    #[default]
    Margin,
    /// By half the view, once the selection leaves it.
    Jump,
}

/// What a filtered list shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum FilterMode {
    /// The items with each word of the filter.
    #[default]
    Substring,
    /// The items with its letters in order, the best match first.
    Fuzzy,
}

/// How much of the screen the focused window takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum ScreenMode {
    /// The side panels and the main window side by side.
    #[default]
    Normal,
    /// The focused side panel alone, sharing the screen with the main window; or the main window
    /// alone, while a diff has focus.
    Half,
    /// The focused side panel, or the focused diff pane, alone on the screen.
    Full,
}

impl ScreenMode {
    /// The mode `universal.nextScreenMode` goes to.
    pub fn next(self) -> Self {
        match self {
            Self::Normal => Self::Half,
            Self::Half => Self::Full,
            Self::Full => Self::Normal,
        }
    }

    /// The mode `universal.prevScreenMode` goes to.
    pub fn previous(self) -> Self {
        match self {
            Self::Normal => Self::Full,
            Self::Half => Self::Normal,
            Self::Full => Self::Half,
        }
    }

    /// The mode `--screen-mode` names.
    pub fn from_arg(arg: &str) -> Option<Self> {
        match arg {
            "normal" => Some(Self::Normal),
            "half" => Some(Self::Half),
            "full" => Some(Self::Full),
            _ => None,
        }
    }
}

/// What the main pane shows while the status panel has focus.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum StatusPanelView {
    /// The selected changes of the files panel, where lazygit has its own dashboard.
    #[default]
    Dashboard,
    AllBranchesLog,
}

/// Where the half screen mode puts the focused side panel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum EnlargedSideViewLocation {
    /// On the left, half the width.
    #[default]
    Left,
    /// Above the main window, a third of the height.
    Top,
}

/// How the staged and unstaged panes share the main window when both show.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize, JsonSchema)]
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum SplitDiff {
    /// Only the sides that have changes.
    #[default]
    Auto,
    Always,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum FileTreeSortOrder {
    #[default]
    Mixed,
    FilesFirst,
    FoldersFirst,
}

#[derive(Debug, Clone, PartialEq, Deserialize, JsonSchema)]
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
    /// The git commands that show the log of all branches, which `a` in the status panel goes
    /// through. Without any, it shows one with the graph of the commits.
    pub all_branches_log_cmds: Vec<String>,
    /// Whether to fetch as a repository opens, then every `refresher.fetchInterval` seconds.
    pub auto_fetch: bool,
    /// Whether a refresh stages the files whose conflicts have been resolved.
    pub auto_stage_resolved_conflicts: bool,
    /// Whether a fetch fetches every remote rather than the default one.
    pub fetch_all: bool,
    /// Which local branches a fetch brings to their upstreams where they are only behind.
    pub auto_forward_branches: AutoForwardBranches,
    pub log: Log,
    /// Whether to commit in the background even when git signs commits, which needs the
    /// terminal for a passphrase otherwise.
    pub override_gpg: bool,
    /// How many characters of a commit's hash to copy, or 0 for all of it.
    pub truncate_copied_commit_hashes_to: usize,
    pub merging: Merging,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum AutoForwardBranches {
    None,
    /// Those of `git.mainBranches`.
    #[default]
    OnlyMainBranches,
    AllBranches,
}

/// lazygit's `git.log`: how the commits panel lists commits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize, JsonSchema)]
#[serde(default, rename_all = "camelCase")]
pub struct Log {
    pub order: LogOrder,
    /// Whether to list the commits of every branch rather than those of the checked-out one.
    pub show_whole_graph: bool,
    pub show_graph: ShowGraph,
}

/// lazygit's `git.log.showGraph`: when the lists of commits draw how they follow one another.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum ShowGraph {
    #[default]
    Always,
    Never,
    /// In the half and full screen modes.
    WhenMaximised,
}

/// The orders of `git log`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum LogOrder {
    /// The newest first. Any other takes reading the whole history.
    #[default]
    Default,
    TopoOrder,
    DateOrder,
    AuthorDateOrder,
}

impl LogOrder {
    /// The flag of `git log` for it.
    pub fn flag(self) -> Option<&'static str> {
        match self {
            Self::Default => None,
            Self::TopoOrder => Some("--topo-order"),
            Self::DateOrder => Some("--date-order"),
            Self::AuthorDateOrder => Some("--author-date-order"),
        }
    }
}

/// lazygit's `git.merging`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, JsonSchema)]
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
            all_branches_log_cmds: Vec::new(),
            auto_fetch: true,
            auto_stage_resolved_conflicts: true,
            fetch_all: true,
            auto_forward_branches: AutoForwardBranches::default(),
            log: Log::default(),
            override_gpg: false,
            truncate_copied_commit_hashes_to: 12,
            merging: Merging::default(),
        }
    }
}

/// An entry of lazygit's `git.diffRenderers`, as `docs/diff-renderers.md` describes it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, JsonSchema)]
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
    /// A minijinja template that stages an entity, or some of its units, itself. Used in place of
    /// `entityPatchCommand` when set.
    pub entity_stage_command: String,
    /// A minijinja template printing, as JSON, what depends on an entity.
    pub consumers_command: String,
    /// A minijinja template printing, as JSON, the files that a range of commits changes, or that
    /// have changed since a commit, in the order to read them. Files can be listed in that of the
    /// first renderer with one.
    pub file_order_command: String,
    pub selected_line_bg_blend: SelectionBlend,
}

impl Git {
    /// The renderer whose `fileOrderCommand` orders files, if one has it.
    pub fn file_orderer(&self) -> Option<&DiffRenderer> {
        self.diff_renderers
            .iter()
            .find(|renderer| !renderer.file_order_command.trim().is_empty())
    }
}

impl DiffRenderer {
    /// Whether it has a command to stage entities with.
    pub fn stages_entities(&self) -> bool {
        [&self.entity_stage_command, &self.entity_patch_command]
            .into_iter()
            .any(|command| !command.trim().is_empty())
    }
}

/// How far a selected row's background goes from a renderer's colour towards the selection's,
/// in percent: at 0 the renderer's stays, and the selection shows only where it gave none.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(try_from = "u8")]
#[schemars(extend("maximum" = 100))]
pub struct SelectionBlend(u8);

impl SelectionBlend {
    pub fn percent(self) -> u8 {
        self.0
    }
}

impl Default for SelectionBlend {
    fn default() -> Self {
        Self(50)
    }
}

impl TryFrom<u8> for SelectionBlend {
    type Error = String;

    fn try_from(percent: u8) -> Result<Self, Self::Error> {
        if percent > 100 {
            return Err(format!("{percent} is not a percentage from 0 to 100"));
        }
        Ok(Self(percent))
    }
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize, JsonSchema)]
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
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum ColorArg {
    #[default]
    Always,
    Never,
}

#[derive(Debug, Clone, PartialEq, Deserialize, JsonSchema)]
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

/// A loaded config, with what it held that poorgit doesn't know.
#[derive(Debug, Default)]
pub struct Loaded<K = IgnoredAny> {
    pub config: Config<K>,
    /// Settings neither poorgit nor lazygit has, such as misspellings. lazygit settings poorgit
    /// doesn't implement yet aren't among them, so a config copied from lazygit loads quietly.
    pub unknown_keys: Vec<UnknownKey>,
}

/// A setting in a config file that neither poorgit nor lazygit has.
#[derive(Debug, PartialEq)]
pub struct UnknownKey {
    pub path: String,
    /// None where the parser can't tell.
    pub line: Option<u64>,
}

impl fmt::Display for UnknownKey {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}", self.path)?;
        match self.line {
            Some(line) => write!(formatter, " (line {line})"),
            None => Ok(()),
        }
    }
}

/// `config.yml` in `config_dir`, or without one in poorgit's directory under `$XDG_CONFIG_HOME` or
/// the platform's config directory, as lazygit finds its own.
pub fn config_path(config_dir: Option<&Path>) -> Option<PathBuf> {
    let dir = config_dir
        .map(Path::to_path_buf)
        .or_else(poorgit_platform::config_dir)?;
    Some(dir.join("config.yml"))
}

/// Reads `path`, falling back to the defaults where it is missing or says nothing.
pub fn load<K: DeserializeOwned + Default>(path: &Path) -> Result<Loaded<K>> {
    let yaml = read_if_present(path)?;
    parse(&yaml).with_context(|| format!("reading {}", path.display()))
}

/// What is in the file at `path`, or nothing if there is none.
fn read_if_present(path: &Path) -> Result<String> {
    match std::fs::read_to_string(path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        read => read.with_context(|| format!("reading {}", path.display())),
    }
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

/// Where `path` is in the YAML. Built from its parts, as a key may itself contain a dot.
fn path_key(path: &serde_ignored::Path<'_>) -> Option<PathKey> {
    use serde_ignored::Path;
    match path {
        Path::Root => Some(PathKey::new()),
        Path::Seq { parent, index } => Some(path_key(parent)?.join_index(*index)),
        Path::Map { parent, key } => Some(path_key(parent)?.join_key(key.as_str())),
        Path::Some { parent } | Path::NewtypeStruct { parent } => path_key(parent),
        // The variant's name may be a key in the YAML, and isn't given.
        Path::NewtypeVariant { .. } => None,
    }
}

/// Reads `yaml` as [`load`] reads a file.
pub fn parse<K: DeserializeOwned + Default>(yaml: &str) -> Result<Loaded<K>> {
    if yaml.trim().is_empty() {
        return Ok(Loaded::default());
    }
    // lazygit reads YAML 1.2, where `n` and `yes` are strings, not booleans.
    let mut options = serde_saphyr::Options::default();
    options.strict_booleans = true;
    let mut unknown_keys = Vec::new();
    let (config, positions) =
        serde_saphyr::with_deserializer_from_str_with_options(yaml, options, |deserializer| {
            deserializer.with_path_map(|deserializer| {
                serde_ignored::deserialize(deserializer, |path| {
                    let name = path.to_string();
                    if !is_lazygit_setting(&name) {
                        unknown_keys.push((name, path_key(&path)));
                    }
                })
            })
        })?;
    let unknown_keys = unknown_keys
        .into_iter()
        .map(|(path, key)| UnknownKey {
            path,
            line: key
                .and_then(|key| positions.key_locations_exact(&key))
                .map(|key| key.reference_location.line()),
        })
        .collect();
    Ok(Loaded {
        config,
        unknown_keys,
    })
}

/// The JSON schema of `config.yml`, with `K` the frontend's keybindings, as the docs site publishes
/// it. It forbids settings neither poorgit nor lazygit has, as lazygit's own schema does, and lists
/// lazygit's others as deprecated, so that a config copied from lazygit checks without errors.
pub fn json_schema<K: JsonSchema + Default>() -> Value {
    let mut schema = SchemaSettings::draft2020_12()
        .with_transform(RecursiveTransform(|schema: &mut Schema| {
            if schema.get("properties").is_some() {
                schema.insert("additionalProperties".into(), false.into());
            }
        }))
        .into_generator()
        .into_root_schema_for::<Config<K>>();
    schema.insert(
        "$id".into(),
        "https://docs.dewet.dev/poorgit/schema/config.json".into(),
    );
    schema.insert("title".into(), "poorgit's config.yml".into());
    schema.insert(
        "description".into(),
        "poorgit's settings, under lazygit's names and with its defaults.".into(),
    );
    let mut schema = schema.to_value();
    // Sorted, a setting comes before those under it, which its empty schema then admits.
    for setting in LAZYGIT_SETTINGS.lines() {
        let (parent, key) = setting.rsplit_once('.').unwrap_or(("", setting));
        let properties = properties_pointer(&schema, parent)
            .and_then(|pointer| schema.pointer_mut(&pointer))
            .and_then(Value::as_object_mut);
        if let Some(properties) = properties {
            properties.entry(key).or_insert_with(|| {
                let message = "A lazygit setting that poorgit skips.";
                // yaml-language-server ignores the standard `deprecated`: it warns with
                // `deprecationMessage`, and leaves the setting out of completions.
                json!({
                    "description": message,
                    "deprecated": true,
                    "deprecationMessage": message,
                })
            });
        }
    }
    schema
}

/// The JSON pointer to the `properties` of the object at the dotted `path`, where `*` is a list's
/// item, if the schema lists them.
fn properties_pointer(schema: &Value, path: &str) -> Option<String> {
    let mut pointer = String::new();
    for segment in path.split('.').filter(|segment| !segment.is_empty()) {
        pointer = resolve_reference(schema, pointer)?;
        if segment == "*" {
            pointer.push_str("/items");
        } else {
            pointer.push_str("/properties/");
            pointer.push_str(segment);
        }
    }
    let pointer = resolve_reference(schema, pointer)? + "/properties";
    schema.pointer(&pointer).is_some().then_some(pointer)
}

/// Where the `$ref` of the schema at `pointer` points, or `pointer` without one.
fn resolve_reference(schema: &Value, pointer: String) -> Option<String> {
    let node = schema.pointer(&pointer)?;
    match node.get("$ref").and_then(Value::as_str) {
        Some(reference) => Some(reference.strip_prefix('#')?.to_owned()),
        None => Some(pointer),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    fn parse(yaml: &str) -> Result<Loaded> {
        super::parse(yaml)
    }

    fn unknown_keys(loaded: &Loaded) -> Vec<String> {
        loaded
            .unknown_keys
            .iter()
            .map(UnknownKey::to_string)
            .collect()
    }

    #[test]
    fn reads_branch_color_patterns_in_the_order_written() -> Result<()> {
        let loaded = parse(
            "gui:\n  theme:\n    branchColorPatterns:\n      main: \"#ff5ea0\"\n      \"^feat/\": magenta\n      \"^bug/\": \"#ff6e5e\"\n",
        )?;
        assert_eq!(loaded.unknown_keys, []);
        let patterns: Vec<(&str, &str)> = loaded
            .config
            .gui
            .theme
            .branch_color_patterns
            .0
            .iter()
            .map(|(pattern, color)| (pattern.as_str(), color.as_str()))
            .collect();
        assert_eq!(
            patterns,
            [
                ("main", "#ff5ea0"),
                ("^feat/", "magenta"),
                ("^bug/", "#ff6e5e")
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
        Ok(())
    }

    #[test]
    fn reads_lazygits_key_names() -> Result<()> {
        let loaded = parse(
            "gui:\n  showFileTree: false\n  fileTreeSortOrder: foldersFirst\n  sidePanelWidth: 0.25\n  showPanelJumps: false\n  mainPanelSplitMode: horizontal\n  splitDiff: always\n  useHunkModeInDiffView: false\n  wrapLinesInDiffView: false\n  scrollOffMargin: 4\n\
             refresher:\n  refreshInterval: 3\n",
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
        assert_eq!(loaded.unknown_keys, []);
        Ok(())
    }

    #[test]
    fn reads_diff_renderers() -> Result<()> {
        let loaded = parse(
            "git:\n  diffRenderers:\n    - command: delta --{{ colorScheme }}\n      \
             entityPatchCommand: semdiff patch\n      consumersCommand: semdiff impact\n      fileOrderCommand: semdiff --json\n    - type: extDiff\n      command: difft\n    \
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
        assert_eq!(renderers[0].file_order_command, "semdiff --json");
        assert_eq!(
            unknown_keys(&loaded),
            ["git.diffRenderers.2.typo (line 12)"]
        );
        Ok(())
    }

    #[test]
    fn reads_each_renderers_selection_blend() -> Result<()> {
        let loaded = parse(
            "git:\n  diffRenderers:\n    - command: delta\n    - command: semdiff\n      \
             selectedLineBgBlend: 0\n",
        )?;
        let blends: Vec<u8> = loaded
            .config
            .git
            .diff_renderers
            .iter()
            .map(|renderer| renderer.selected_line_bg_blend.percent())
            .collect();
        assert_eq!(blends, [50, 0]);
        assert_eq!(loaded.unknown_keys, []);
        assert!(
            parse("git:\n  diffRenderers:\n    - selectedLineBgBlend: 101\n").is_err(),
            "a percentage"
        );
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
        assert_eq!(
            unknown_keys(&loaded),
            ["gui.notASetting (line 4)", "nonsense (line 7)"]
        );
        Ok(())
    }

    #[test]
    fn finds_the_line_of_an_unknown_setting_with_a_dot_in_its_name() -> Result<()> {
        let loaded = parse("# mine\ngui:\n  not.a.setting:\n    nested: 1\n")?;
        assert_eq!(unknown_keys(&loaded), ["gui.not.a.setting (line 3)"]);
        Ok(())
    }

    #[test]
    fn schema_deprecates_lazygits_other_settings_and_forbids_the_rest() {
        let schema = json_schema::<()>();
        let at = |pointer: &str| schema.pointer(pointer).cloned().unwrap_or_default();
        assert_eq!(at("/$defs/Gui/properties/language/deprecated"), true);
        assert_eq!(
            at("/$defs/Gui/properties/showFileTree/deprecated"),
            Value::Null
        );
        assert_eq!(at("/properties/customCommands/deprecated"), true);
        assert_eq!(
            at("/properties/customCommands/properties"),
            Value::Null,
            "a deprecated setting takes anything under it"
        );
        assert_eq!(at("/$defs/Gui/additionalProperties"), false);
        assert_eq!(at("/additionalProperties"), false);
    }

    #[test]
    fn reads_a_missing_file_as_the_defaults() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let loaded: Loaded = load(&dir.path().join("config.yml"))?;
        assert_eq!(loaded.config, Config::default());
        Ok(())
    }
}

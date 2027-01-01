//! The diff panes: what they show, selecting in them, and what is done with the selection.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use poorgit_agents::{Agent, Agents, Comment as AgentComment, Delivery, Via};
use poorgit_config::{DiffRenderer, DiffRendererKind, ScreenMode, SplitDiff, StatusPanelView};
use poorgit_core::{
    AgentCommand, AgentEvent, Change, Command, DiffRequest, DiffSelection, DiffSettings, DiscardOp,
    EntityStaging, FileVersion, OfDiff, SelectedLines, Source,
};
use poorgit_diff::FileLines;
use poorgit_diff::selection::{self, Blocks, Row as SelectRow, Selection};
use poorgit_filetree::Layout;
use poorgit_git::bstr::BString;
use poorgit_git::{DiffSide, File, short_hash};
use poorgit_hosting::pull_request::Reviewable;
use poorgit_renderer::{Consumers, Update};
use ratatui::layout::{Direction, Rect};

use super::comparing::between;
use super::keys::ViewKey;
use super::{
    Action, App, CopyAction, Effect, FINDING_AGENTS, FINDING_CONSUMERS, Focus, Move, NO_ENTITY,
    Navigation, PullRequestAction, ReviewAction, SENDING_COMMENT, STILL_READING, TerminalUser,
    View,
};
use crate::consumers::{self, ConsumersPopup, ConsumersRequest};
use crate::keybindings::{Key, KeyCode};
use crate::layout::{self, Panel, Size};
use crate::pane::{DiffPane, PaneId, Rendering};
use crate::popup::{Chosen, MenuItem, Popup, TextBox, Written};
use crate::scrolling::Scroll;
use crate::text::shorten;
use crate::{diffstat, status, view};

/// Staging of entities to start, and the row it goes from, whose place among the changes the
/// selection carries on from.
struct EntityStage {
    effect: Effect,
    from: usize,
}

/// Where the selection carries on once what it covered has been staged: at the change in its
/// place, as the diff renders again.
#[derive(Debug)]
pub(super) struct CarryOn {
    ordinal: usize,
    mode: selection::Mode,
    /// Each pane's swaps once the refresh after staging has asked for its re-render; `None`
    /// until then.
    pub(super) swaps: Option<[u64; 2]>,
}

/// Which sides of a diff have changes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct Sides {
    unstaged: bool,
    staged: bool,
}

/// The log of all branches, which the status panel shows once asked to until another panel has
/// focus.
#[derive(Debug, Default)]
pub(super) struct AllBranchesLog {
    /// Which of the commands shows it.
    index: usize,
    is_asked_for: bool,
}

impl AllBranchesLog {
    /// Goes back to what the status panel shows without being asked.
    pub(super) fn leave(&mut self) {
        self.is_asked_for = false;
    }
}

/// The menu section of agents that may have nothing to do with the repository.
pub(super) const ELSEWHERE: &str = "Elsewhere";

/// Which of `git.diffRenderers` draws the diffs.
#[derive(Default)]
pub(super) struct RendererChoice {
    /// The one that `|` has picked.
    picked: usize,
    /// The one to go back to when the main pane loses focus, after taking focus switched to
    /// `git.focusedDiffRenderer`; `None` once the user cycles.
    browsing: Option<usize>,
    /// What each one's probe found.
    speaks_osc1717: HashMap<usize, bool>,
}

/// What a key does to the diff shown, or to how it is shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiffAction {
    /// Opens the diff shown in the tool that git's config names.
    OpenTool,
    ShowAllBranchesLog {
        backward: bool,
    },
    Stage,
    StageEntity,
    StageChangeUnit,
    /// Discards the selected lines, or unstages them in the staged pane.
    DiscardLines,
    ShowConsumers,
    CycleRenderers,
    CycleRenderersReverse,
    /// Adds `by` lines of context to the diff, or takes them away if negative.
    ChangeContext(i32),
    ChangeRenameThreshold(i32),
    ToggleWhitespace,
    ToggleGenerated,
    /// Opens the diff's selected line in the editor.
    EditLine,
}

impl DiffAction {
    pub(super) fn description(self) -> &'static str {
        match self {
            DiffAction::OpenTool => "Open external diff tool (git difftool)",
            DiffAction::ShowAllBranchesLog { backward: false } => "Show/cycle all branch logs",
            DiffAction::ShowAllBranchesLog { backward: true } => {
                "Show/cycle all branch logs (reverse)"
            }
            DiffAction::Stage => "Stage",
            DiffAction::StageEntity => "Stage entity",
            DiffAction::StageChangeUnit => "Stage change unit",
            DiffAction::ShowConsumers => "Show consumers",
            DiffAction::CycleRenderers => "Cycle diff renderers",
            DiffAction::CycleRenderersReverse => "Cycle diff renderers (reverse)",
            DiffAction::ChangeContext(by) if by > 0 => "Increase diff context size",
            DiffAction::ChangeContext(_) => "Decrease diff context size",
            DiffAction::ChangeRenameThreshold(by) if by > 0 => {
                "Increase rename similarity threshold"
            }
            DiffAction::ChangeRenameThreshold(_) => "Decrease rename similarity threshold",
            DiffAction::ToggleWhitespace => "Toggle whitespace",
            DiffAction::ToggleGenerated => "Show or hide generated files",
            DiffAction::DiscardLines => "Discard",
            DiffAction::EditLine => "Edit file",
        }
    }
}

impl App {
    pub(super) fn agent_event(&mut self, event: AgentEvent) -> Vec<Effect> {
        match event {
            AgentEvent::CommentWritten(Ok(comment)) => {
                return vec![self.find_agents(comment)];
            }
            AgentEvent::CommentWritten(Err(error)) => self.comment_not_written(error),
            AgentEvent::AgentsFound(found) => self.agents_found(found),
            AgentEvent::CommentSent {
                comment,
                to,
                result,
            } => return self.comment_sent(comment, &to, result),
        }
        vec![]
    }

    pub(super) fn act_on_diff(&mut self, action: DiffAction) -> Vec<Effect> {
        match action {
            DiffAction::OpenTool => self.open_diff_tool(),
            DiffAction::ShowAllBranchesLog { backward } => self.show_all_branches_log(backward),
            DiffAction::Stage => self.stage(),
            DiffAction::StageEntity => self.stage_by_entity(false),
            DiffAction::StageChangeUnit => self.stage_by_entity(true),
            DiffAction::DiscardLines => self.discard_lines(),
            DiffAction::ShowConsumers => self.show_consumers(),
            DiffAction::CycleRenderers => self.cycle_renderers(1),
            DiffAction::ChangeContext(by) => self.change_context(by),
            DiffAction::ChangeRenameThreshold(by) => self.change_rename_threshold(by),
            DiffAction::ToggleWhitespace => self.toggle_whitespace(),
            DiffAction::ToggleGenerated => self.toggle_generated(),
            DiffAction::CycleRenderersReverse => {
                let renderers = self.config.git.diff_renderers.len();
                self.cycle_renderers(renderers.saturating_sub(1))
            }
            DiffAction::EditLine => self.edit_line(),
        }
    }

    pub(super) fn rendered(
        &mut self,
        pane: PaneId,
        request: &DiffRequest,
        update: Result<Update, String>,
    ) -> Vec<Effect> {
        let update = match update {
            Ok(update) => update,
            Err(error) => {
                self.notice = Some(error);
                self.pane_mut(pane).render_failed(request);
                return vec![];
            }
        };
        let page = self.page(pane);
        let mut effects = self.pane_mut(pane).rendered(request, update, page);
        if self
            .pane(pane)
            .shown
            .as_ref()
            .is_some_and(|shown| shown.done)
        {
            effects.extend(self.finish_jump(pane));
        }
        effects.extend(self.carry_on_after_staging(pane));
        if self.focused_pane() == Some(pane)
            && self.carry_on.is_none()
            && let Some(done) = self.pane(pane).shown.as_ref().map(|shown| shown.done)
        {
            let once_read = self.pane_mut(pane).once_read.take();
            if self.pane(pane).selection.is_none() {
                self.establish_selection(pane);
            }
            effects.extend(self.go_to_thread());
            match once_read {
                Some(to) if done => effects.extend(self.select_in_pane(to)),
                Some(_) => {
                    self.pane_mut(pane).once_read = once_read;
                    // A refresh's render replaces the one asked to read this far.
                    effects.push(self.pane_mut(pane).read_all());
                }
                None => {}
            }
        }
        // The staged pane fits its content, so either pane may have grown.
        effects.extend(self.read_to_pane_heights());
        effects
    }

    /// Reads further into each pane's rendering, for a pane that has grown.
    pub(super) fn read_to_pane_heights(&mut self) -> Vec<Effect> {
        PaneId::ALL
            .into_iter()
            .flat_map(|pane| {
                let page = self.page(pane);
                self.pane_mut(pane).read_more(page)
            })
            .collect()
    }

    pub fn pane(&self, pane: PaneId) -> &DiffPane {
        match pane {
            PaneId::Main => &self.main,
            PaneId::Secondary => &self.secondary,
        }
    }

    pub(super) fn pane_mut(&mut self, pane: PaneId) -> &mut DiffPane {
        match pane {
            PaneId::Main => &mut self.main,
            PaneId::Secondary => &mut self.secondary,
        }
    }

    /// The pane `universal.focusMainView` focuses: the main one, or the staged one while it is
    /// the only one shown.
    pub fn main_view_pane(&self) -> PaneId {
        if self.shows(PaneId::Main) {
            PaneId::Main
        } else {
            PaneId::Secondary
        }
    }

    /// Whether the selected node's diff shows `pane`: a side with changes, or with
    /// `gui.splitDiff: always` both, and the unstaged side when neither has any.
    pub fn shows(&self, pane: PaneId) -> bool {
        if !self.diffs_files() {
            return pane == PaneId::Main;
        }
        let always = self.config.gui.split_diff == SplitDiff::Always;
        let staged = self.sides.staged || always;
        match pane {
            PaneId::Main => self.sides.unstaged || always || !staged,
            PaneId::Secondary => staged,
        }
    }

    /// Whether `pane` is shown with changes to act on.
    pub(super) fn workable(&self, pane: PaneId) -> bool {
        self.shows(pane)
            && match pane {
                PaneId::Main => self.sides.unstaged,
                PaneId::Secondary => self.sides.staged,
            }
    }

    /// Where `pane` is drawn, if it is shown. A pane shown alone takes the whole main window, as
    /// the focused one does in the full screen mode. Two side by side share it, the staged one on
    /// the right. Stacked, the staged one is below, the focused one taller by
    /// `gui.expandedMainPaneWeight` under `gui.expandFocusedMainPane`, and the staged one fitted
    /// to its content where that takes less than its share, so a few staged lines leave the rest
    /// to the unstaged ones. The full screen mode leaves a focused side panel the screen, and the
    /// panes none.
    pub fn pane_area(&self, pane: PaneId) -> Option<Rect> {
        let section = self.areas().main;
        if !self.shows(pane) || section.is_empty() {
            return None;
        }
        let other = pane.other();
        if !self.shows(other) {
            return Some(section);
        }
        if self.screen_mode == ScreenMode::Full
            && let Some(focused) = self.focused_pane()
        {
            return (pane == focused).then_some(section);
        }
        let [main, secondary] = if self.side_by_side() {
            layout::split(section, Direction::Horizontal, [Size::Weight(1); 2])
        } else {
            let gui = &self.config.gui;
            let weights = PaneId::ALL.map(|pane| {
                if gui.expand_focused_main_pane && self.focused_pane() == Some(pane) {
                    gui.expanded_main_pane_weight.max(1)
                } else {
                    1
                }
            });
            // Until a rendering is shown, or while it has rows left to read, how tall it is
            // isn't known, and the pane takes its share.
            let fitted = self
                .secondary
                .shown
                .as_ref()
                .filter(|shown| shown.done)
                .and_then(|shown| u16::try_from(shown.height().max(1) + 2).ok());
            layout::stacked_panes(section, weights, fitted)
        };
        Some(match pane {
            PaneId::Main => main,
            PaneId::Secondary => secondary,
        })
    }

    /// `pane`'s title, naming in the focused pane the entity of the selected unit or entity, where
    /// the renderer names it. A selected line names none: stepping line by line crosses rows of
    /// no entity, and the title would flicker.
    pub fn pane_title(&self, pane: PaneId) -> String {
        if self.is_reviewing() {
            return match self.reviews.list.selected() {
                Some(Reviewable {
                    summary: pull_request,
                    ..
                }) => {
                    let showing = self
                        .selected_breadcrumb(pane)
                        .filter(|_| self.review_page().is_none())
                        .unwrap_or_else(|| pull_request.title.clone());
                    let since = self.reviews.since_label();
                    format!("#{}{since} · {showing}", pull_request.number)
                }
                None => "Pull request".to_owned(),
            };
        }
        if let Some(Source::CommitRange { first, last, .. }) = self
            .pane(pane)
            .shown
            .as_ref()
            .map(|shown| &shown.diff.request.source)
            .filter(|_| !self.diffs_files())
        {
            return format!(
                "Patch · Showing diff for range {}-{}",
                short_hash(first),
                short_hash(last)
            );
        }
        if self.shows_all_branches_log() {
            return match self.all_branches_logs().len() {
                1 => "Log".to_owned(),
                logs => format!("Log {} of {logs}", self.all_branches_log.index + 1),
            };
        }
        let title = match pane {
            _ if self.focused == Panel::Branches
                && !matches!(
                    self.view(Panel::Branches),
                    View::BranchCommits | View::CommitFiles
                ) =>
            {
                "Log"
            }
            _ if !self.diffs_files() => "Patch",
            _ if self.selected_node().is_none() => "Diff",
            _ if self.shown_merge().is_some() => "Merge conflicts",
            PaneId::Main => "Unstaged changes",
            PaneId::Secondary => "Staged changes",
        };
        match self.selected_breadcrumb(pane) {
            Some(breadcrumb) => format!("{title} · {breadcrumb}"),
            None => title.to_owned(),
        }
    }

    /// The name of the entity of the unit or entity selected in `pane`, if it has focus.
    pub(super) fn selected_breadcrumb(&self, pane: PaneId) -> Option<String> {
        let shown = self.pane(pane);
        let selection = shown
            .selection
            .filter(|selection| self.focused_pane() == Some(pane) && selection.selects_blocks())?;
        let headed = shown.shown.as_ref()?.headed_at(selection.cursor)?;
        Some(headed.breadcrumb.clone())
    }

    /// How many rows `pane` shows at once.
    pub(super) fn page(&self, pane: PaneId) -> usize {
        self.pane_area(pane)
            .map_or(1, |area| usize::from(layout::inner(area).height).max(1))
    }

    pub(super) fn switch_pane(&mut self) {
        let Some(focused) = self.focused_pane() else {
            return;
        };
        let other = focused.other();
        if self.shows(other) {
            let user_blocks = match self.pane(focused).selection {
                Some(Selection {
                    mode:
                        selection::Mode::Hunk {
                            user_enabled: true,
                            blocks,
                        },
                    ..
                }) => Some(blocks),
                _ => None,
            };
            self.focus = Focus::Pane(other);
            self.establish_selection(other);
            let pane = self.pane_mut(other);
            if let (Some(blocks), Some(selection)) = (user_blocks, pane.selection) {
                pane.selection = Some(selection::carry_hunk_mode(
                    selection,
                    &pane.select_rows(),
                    blocks,
                ));
            }
        }
    }

    /// The width of the gutter beside a diff of `source`, none if nothing marks its lines.
    fn gutter_width(&self, source: &Source) -> u16 {
        if self.marked_patch(source).is_some() || self.under_review(source).is_some() {
            layout::GUTTER_WIDTH
        } else {
            0
        }
    }

    /// Where `pane`'s diff is drawn, beside the gutter if it has one.
    pub fn diff_area(&self, pane: PaneId) -> Option<Rect> {
        let mut area = layout::inner(self.pane_area(pane)?);
        if let Some(shown) = &self.pane(pane).shown {
            let gutter = self
                .gutter_width(&shown.diff.request.source)
                .min(area.width);
            area.x += gutter;
            area.width -= gutter;
        }
        Some(area)
    }

    /// Focuses `pane` and starts its selection, switching the renderer to
    /// `git.focusedDiffRenderer` as the diff panes take focus.
    pub(super) fn focus_pane(&mut self, pane: PaneId) -> Vec<Effect> {
        self.leave_command_log();
        let was_focused = self.main_focused();
        self.focus = Focus::Pane(pane);
        let effects = if was_focused {
            vec![]
        } else {
            self.switch_to_focused_renderer();
            self.show_selected_diff()
        };
        self.establish_selection(pane);
        effects
    }

    /// Whether a selection in `pane` starts as a hunk.
    pub(super) fn hunk_mode(&self, pane: PaneId, rows: &[SelectRow]) -> bool {
        let complete = self
            .pane(pane)
            .shown
            .as_ref()
            .is_some_and(|shown| shown.done);
        selection::hunk_mode_applies(rows, self.config.gui.use_hunk_mode_in_diff_view, complete)
    }

    /// Starts the selection of `pane` on what it shows, as it takes focus.
    pub(super) fn establish_selection(&mut self, pane: PaneId) {
        let selection = self.initial_selection(pane);
        let pane = self.pane_mut(pane);
        pane.once_read = None;
        pane.selection = selection;
    }

    pub(super) fn initial_selection(&self, pane: PaneId) -> Option<Selection> {
        let rows = self.pane(pane).select_rows();
        let hunks = self.hunk_mode(pane, &rows);
        let visible = self.pane(pane).visible_rows(self.page(pane));
        selection::establish(&rows, visible, hunks)
    }

    /// Changes the focused pane's selection, if it has one, and brings it into view.
    pub(super) fn move_selection(
        &mut self,
        change: impl FnOnce(Selection, &[SelectRow]) -> Selection,
    ) -> Vec<Effect> {
        self.change_selection(change, DiffPane::select)
    }

    /// Changes the focused pane's selection, if it has one, by a step, and scrolls with it.
    fn step_selection(
        &mut self,
        change: impl FnOnce(Selection, &[SelectRow]) -> Selection,
    ) -> Vec<Effect> {
        let scroll_off = self.config.gui.scroll_off();
        self.change_selection(change, |pane, selection, page| {
            pane.step(selection, page, scroll_off)
        })
    }

    /// Steps to the next line or block of the focused pane, or the one before, once the rest of a
    /// block too tall for the pane has been scrolled through.
    fn step_through_diff(&mut self, down: bool) -> Vec<Effect> {
        let id = self.current_pane();
        let page = self.page(id);
        let pane = self.pane_mut(id);
        if pane.read_through_block(page, down) {
            pane.once_read = None;
            return pane.read_more(page);
        }
        let before = pane.selection;
        let by = if down { 1 } else { -1 };
        let effects = self.step_selection(|selection, rows| selection::step(selection, rows, by));
        let pane = self.pane_mut(id);
        if !down && pane.selection != before {
            pane.show_end_of_tall_block(page);
        }
        effects
    }

    /// Has the focused pane `select` its selection as `change` leaves it, if it has one.
    fn change_selection(
        &mut self,
        change: impl FnOnce(Selection, &[SelectRow]) -> Selection,
        select: impl FnOnce(&mut DiffPane, Selection, usize) -> Vec<Effect>,
    ) -> Vec<Effect> {
        let id = self.current_pane();
        let page = self.page(id);
        let pane = self.pane_mut(id);
        let Some(selection) = pane.selection else {
            return vec![];
        };
        let selection = change(selection, &pane.select_rows());
        pane.once_read = None;
        select(pane, selection, page)
    }

    /// Stages what the focused pane has selected, or unstages it in the staged pane. Whole units
    /// or entities go through the renderer's `entityStageCommand` or `entityPatchCommand` where it
    /// has one, since the renderer knows where one ends better than the lines of a diff can say.
    pub(super) fn stage(&mut self) -> Vec<Effect> {
        if let Some(source) = self.patch_source(PaneId::Main) {
            return self.toggle_patch_lines(source);
        }
        // The last one is still to land; acting before it has would act on the diff as it was.
        if self.carry_on.is_some() || !self.diffs_files() {
            return vec![];
        }
        let selection = self.pane(self.current_pane()).selection;
        if let Some(blocks) = selection
            .filter(Selection::selects_blocks)
            .map(|selection| selection.blocks())
            && let Ok(stage) = self.entity_stage(blocks == Blocks::Hunks)
        {
            return self.start_staging_entities(stage);
        }
        // A patch is placed by its context lines; without them git can't apply it.
        if self.config.git.diff_context_size == 0 {
            return self.refuse_without_context("Staging or unstaging changes");
        }
        match self.selected_lines() {
            Ok(files) if files.is_empty() => vec![],
            Ok(files) => {
                self.carry_on_from(None);
                self.send_change(Change::Stage(files))
            }
            Err(error) => {
                self.notice = Some(error);
                vec![]
            }
        }
    }

    /// Discards the lines the focused pane has selected, from the working tree or the commit whose
    /// diff it is, or in the staged pane unstages what it has, which loses nothing.
    pub(super) fn discard_lines(&mut self) -> Vec<Effect> {
        if self.current_pane() == PaneId::Secondary {
            return self.stage();
        }
        if let Some(source) = self.patch_source(PaneId::Main) {
            if self.config.git.diff_context_size == 0 {
                return self.refuse_without_context("Removing lines from a commit");
            }
            self.confirm_discarding_commit_lines(source);
            return vec![];
        }
        if self.carry_on.is_some() {
            return vec![];
        }
        if self.config.git.diff_context_size == 0 {
            return self.refuse_without_context("Discarding changes");
        }
        match self.selected_lines() {
            Ok(files) if files.is_empty() => vec![],
            Ok(files) => {
                let ask = !self.config.gui.skip_discard_change_warning;
                self.discard(DiscardOp::Lines { files, ask }, Vec::new())
            }
            Err(error) => self.refuse(error),
        }
    }

    /// `stageEntity` and `stageChangeUnit`: stages the entities, or the change units, of the
    /// selected rows, or unstages them in the staged pane.
    pub(super) fn stage_by_entity(&mut self, by_unit: bool) -> Vec<Effect> {
        if self.carry_on.is_some() || !self.diffs_files() {
            return vec![];
        }
        match self.entity_stage(by_unit) {
            Ok(stage) => self.start_staging_entities(stage),
            Err(error) => {
                self.notice = Some(error);
                vec![]
            }
        }
    }

    /// `showConsumers`: asks the renderer that drew the focused pane what depends on the entity
    /// of the selected row.
    pub(super) fn show_consumers(&mut self) -> Vec<Effect> {
        if !self.capabilities.consumers {
            return self.refuse("Consumers are disabled");
        }
        match self.consumers_request() {
            Ok(request) => {
                self.statuses.start(FINDING_CONSUMERS);
                vec![Effect::Core(Command::FindConsumers(request))]
            }
            Err(error) => self.refuse(error),
        }
    }

    /// Asks for a comment on the selected lines of the focused pane.
    pub(super) fn comment_to_agent(&mut self) -> Vec<Effect> {
        if !self.capabilities.agents {
            return self.refuse("Agents are disabled");
        }
        match self.comment_on() {
            Ok(on) => {
                let title = match on.files().as_slice() {
                    [file] => format!("Comment on {} {}", file.path, file.describe()),
                    files => format!("Comment on {} files", files.len()),
                };
                self.write(title.trim_end().to_owned(), Written::AgentComment(on));
                vec![]
            }
            Err(error) => self.refuse(error),
        }
    }

    fn comment_on(&self) -> Result<DiffSelection, String> {
        let pane = self.pane(self.current_pane());
        let (Some(selection), Some(shown)) = (pane.selection, &pane.shown) else {
            return Err("There are no lines of a file to comment on".into());
        };
        let files = FileLines::of(shown.selected_lines(selection));
        match self.patch_commit(&shown.diff.request.source) {
            Some(hash) if !files.is_empty() => Ok(DiffSelection::Commit {
                hash: hash.to_owned(),
                files,
            }),
            _ => shown.diff.comment_on(files, self.files.tree.files()),
        }
    }

    /// Forgets the draft if it is `comment`, and not one typed since.
    pub(super) fn forget_draft(&mut self, comment: &AgentComment) {
        self.unsent
            .take_if(|unsent| unsent.for_agent.as_ref() == Some(&comment.text));
    }

    pub(super) fn find_agents(&mut self, comment: AgentComment) -> Effect {
        self.statuses.start(FINDING_AGENTS);
        self.unaddressed = Some(comment);
        Effect::Core(Command::Agent(AgentCommand::FindAgents))
    }

    /// Offers the `agents`, with none selected that may have nothing to do with the repository:
    /// those come after copying the comment.
    fn open_agents_menu(&mut self, comment: AgentComment, found: Agents) {
        let item = |agent, section| agent_item(agent, section, comment.clone());
        let mut items: Vec<MenuItem> = (found.in_repository.into_iter())
            .map(|agent| item(agent, "In this repository"))
            .collect();
        items.push(MenuItem {
            label: "Copy to clipboard".into(),
            keys: vec![Key::new(KeyCode::Char('y'))],
            section: Some("No agent"),
            then: Chosen::CopyComment(comment.clone()),
        });
        items.extend((found.nearby.into_iter()).map(|agent| item(agent, "Nearby")));
        if !found.elsewhere.is_empty() {
            items.push(MenuItem {
                label: format!("Agents in other folders ({})…", found.elsewhere.len()),
                keys: vec![Key::new(KeyCode::Char('o'))],
                section: Some(ELSEWHERE),
                then: Chosen::AgentsElsewhere {
                    agents: found.elsewhere,
                    comment,
                },
            });
        }
        self.open_items_menu("Send comment to", items);
    }

    /// The renderer that drew the focused pane, if `can` says it can act.
    fn acting_renderer(&self, can: impl Fn(&DiffRenderer) -> bool) -> Option<usize> {
        let shown = self.pane(self.current_pane()).shown.as_ref()?;
        let index = shown.diff.request.renderer?;
        let renderer = self.config.git.diff_renderers.get(index)?;
        can(renderer).then_some(index)
    }

    fn consumers_request(&self) -> Result<ConsumersRequest, &'static str> {
        let pane = self.pane(self.current_pane());
        let renderer = self
            .acting_renderer(|renderer| !renderer.consumers_command.trim().is_empty())
            .ok_or("The diff renderer has no consumersCommand")?;
        let (Some(selection), Some(shown)) = (pane.selection, &pane.shown) else {
            return Err(NO_ENTITY);
        };
        let lines = shown.diff_lines();
        let (line, entity) = lines
            .get(selection.cursor)
            .into_iter()
            .flatten()
            .find_map(|line| Some((line, line.entity.as_ref()?)))
            .ok_or(NO_ENTITY)?;
        Ok(ConsumersRequest {
            renderer,
            entity: entity.id.clone(),
            path: line.path.clone(),
            depth: 1,
        })
    }

    /// A key while the consumers popup is open: moving, opening a consumer in the editor,
    /// changing the depth, or closing it.
    pub(super) fn consumers_key(&mut self, key: &Key) -> Vec<Effect> {
        let height = layout::popup_rows(self.body_area());
        let Some(Popup::Consumers(popup)) = self.popups.shown_mut() else {
            return vec![];
        };
        let keys = &self.config.keybinding.universal;
        let prompt = popup.prompt_rows();
        let selected = popup.list().key(keys, key, prompt + popup.selected, height);
        let outcome = if let Some(row) = selected {
            popup.selected = row - prompt;
            consumers::Outcome::Stay
        } else if keys.confirm.contains(key) {
            popup.confirm()
        } else if *key == consumers::DEPTH_KEY {
            consumers::Outcome::Find(popup.request.deeper())
        } else if keys.return_.contains(key) || keys.quit.contains(key) {
            consumers::Outcome::Close
        } else {
            consumers::Outcome::Stay
        };
        match outcome {
            consumers::Outcome::Stay => vec![],
            consumers::Outcome::Close => {
                self.popups.close();
                vec![]
            }
            consumers::Outcome::Edit { path, line } => {
                self.popups.close();
                vec![Effect::Edit {
                    paths: vec![path],
                    line: Some(line),
                    // A report may name a file deleted since.
                    diff: Some(OfDiff {
                        worktree: None,
                        version: FileVersion::WorkingTree,
                    }),
                }]
            }
            consumers::Outcome::Find(request) => {
                self.statuses.start(FINDING_CONSUMERS);
                vec![Effect::Core(Command::FindConsumers(request))]
            }
        }
    }

    /// The change lines the focused pane has selected, by file.
    fn selected_lines(&self) -> Result<Vec<SelectedLines>, String> {
        let id = self.current_pane();
        let pane = self.pane(id);
        let (Some(selection), Some(shown), Some(node)) =
            (pane.selection, &pane.shown, self.selected_node())
        else {
            return Ok(Vec::new());
        };
        if pane.selects_unread() {
            return Err(STILL_READING.into());
        }
        SelectedLines::of(shown.selected_lines(selection), node.files(), id.side())
    }

    /// The entities, or `by_unit` the change units, of the focused pane's selected rows, as the
    /// renderer that drew them says, with that renderer's command to stage them.
    fn entity_stage(&self, by_unit: bool) -> Result<EntityStage, String> {
        let id = self.current_pane();
        let pane = self.pane(id);
        let renderer = self
            .acting_renderer(DiffRenderer::stages_entities)
            .ok_or("The diff renderer has no entityStageCommand or entityPatchCommand")?;
        let (Some(selection), Some(shown), Some(node)) =
            (pane.selection, &pane.shown, self.selected_node())
        else {
            return Err(NO_ENTITY.into());
        };
        let selected = shown.selected_lines(selection);
        let stagings = EntityStaging::of(selected, by_unit, node.files(), id.side())?;
        if stagings.is_empty() {
            return Err(NO_ENTITY.into());
        }
        Ok(EntityStage {
            effect: Effect::Core(Command::Change(Change::StageEntities {
                renderer,
                stagings,
            })),
            // The rows of the unit or entity above the selection go with it.
            from: selection::entity_target_start(
                &shown.select_rows(),
                selection.rows().start,
                by_unit,
            ),
        })
    }

    fn start_staging_entities(&mut self, stage: EntityStage) -> Vec<Effect> {
        self.carry_on_from(Some(stage.from));
        vec![stage.effect]
    }

    /// Remembers the place among the changes of the row `from`, or else of the first one
    /// selected, for the selection to carry on there once the changes selected are gone.
    pub(super) fn carry_on_from(&mut self, from: Option<usize>) {
        let pane = self.pane(self.current_pane());
        self.carry_on = pane.selection.map(|selection| {
            let mode = selection.carried_mode();
            let from = from.unwrap_or(selection.rows().start);
            CarryOn {
                ordinal: selection::change_ordinal(&pane.select_rows(), from, mode),
                mode,
                swaps: None,
            }
        });
    }

    /// Once `pane` shows the diff as staging left it, and has focus, puts the selection on the
    /// change that took the place of the one staged.
    pub(super) fn carry_on_after_staging(&mut self, pane: PaneId) -> Vec<Effect> {
        let Some(CarryOn {
            ordinal,
            mode,
            swaps: Some(swaps),
        }) = self.carry_on
        else {
            return vec![];
        };
        let index = match pane {
            PaneId::Main => 0,
            PaneId::Secondary => 1,
        };
        let page = self.page(pane);
        let focused = self.focused_pane() == Some(pane);
        let current = self.pane(pane);
        let Some(rendering) = current
            .shown
            .as_ref()
            .filter(|_| focused && current.swaps > swaps[index])
        else {
            return vec![];
        };
        let rows = current.select_rows();
        if !selection::is_change_read(&rows, ordinal, mode, rendering.done) {
            let rows = 2 * rendering.height().max(page);
            return vec![Effect::ReadRender { pane, rows }];
        }
        self.carry_on = None;
        self.select_change(pane, &rows, ordinal, mode)
    }

    /// Selects the change of `pane` with `ordinal` among `rows`, its selectable rows, or the
    /// last, and brings it into view.
    pub(super) fn select_change(
        &mut self,
        pane: PaneId,
        rows: &[selection::Row],
        ordinal: usize,
        mode: selection::Mode,
    ) -> Vec<Effect> {
        let page = self.page(pane);
        let shown = self.pane_mut(pane);
        match selection::at_change(rows, ordinal, mode) {
            Some(selection) => shown.select(selection, page),
            None => {
                shown.selection = None;
                shown.read_more(page)
            }
        }
    }

    pub(super) fn select_in_pane(&mut self, to: Move) -> Vec<Effect> {
        if let Move::Match(to) = to {
            return self.go_to_match_in_pane(to);
        }
        let before = self.pane(self.current_pane()).selection;
        let mut effects = match to {
            _ if before.is_none() => self.scroll_unselectable(to),
            Move::PrevPage => self.page_selection(false),
            Move::NextPage => self.page_selection(true),
            Move::PrevFile => self.go_to_file(false),
            Move::NextFile => self.go_to_file(true),
            Move::ExtendUp | Move::ExtendDown => {
                let by = if to == Move::ExtendDown { 1 } else { -1 };
                self.step_selection(|selection, rows| selection::extend(selection, rows, by))
            }
            Move::PrevHunk | Move::NextHunk => {
                let forward = to == Move::NextHunk;
                self.step_selection(|selection, rows| {
                    selection::next_hunk(selection, rows, forward)
                })
            }
            _ => self.move_selection(|selection, rows| match to {
                Move::ToggleHunk => selection::toggle_hunk(selection, rows),
                Move::ToggleRange => selection::toggle_range(selection),
                Move::Top => selection::jump(selection, rows, false),
                Move::Bottom => selection::jump(selection, rows, true),
                _ => selection,
            }),
        };
        let pane = self.pane_mut(self.current_pane());
        let reading = pane.shown.as_ref().is_some_and(|shown| !shown.done);
        // As the fork's `navigate`: going down to what isn't found yet reads the rest of the
        // diff and looks again, rather than concluding there is none.
        let waits = match to {
            Move::Bottom => true,
            Move::NextHunk | Move::NextFile => before.is_some() && pane.selection == before,
            _ => false,
        };
        if waits && reading {
            pane.once_read = Some(to);
            effects.push(pane.read_all());
        }
        effects
    }

    /// Moves the view over the focused pane's diff, which has nothing to select, as `to` would
    /// move the selection.
    fn scroll_unselectable(&mut self, to: Move) -> Vec<Effect> {
        let page = self.page(self.current_pane());
        let pane = self.pane_mut(self.current_pane());
        pane.once_read = None;
        let height = pane.shown.as_ref().map_or(0, Rendering::height);
        let last = height.saturating_sub(page);
        match to {
            Move::PrevPage => pane.scroll_up((page - 1).max(1)),
            Move::NextPage if pane.offset < last => {
                pane.offset = (pane.offset + (page - 1).max(1)).min(last);
                return pane.read_more(page);
            }
            Move::Top => pane.offset = 0,
            Move::Bottom => pane.offset = last,
            _ => {}
        }
        vec![]
    }

    /// Moves the selection by a page, through a line taller than the pane before going on from it.
    fn page_selection(&mut self, down: bool) -> Vec<Effect> {
        let page = self.page(self.current_pane());
        let pane = self.pane_mut(self.current_pane());
        let Some(before) = pane.selection else {
            return vec![];
        };
        let offset = pane.offset;
        if let Some(paged) = pane.offset_paged(offset, page, down) {
            pane.offset = paged;
            pane.once_read = None;
            return pane.read_more(page);
        }
        let by = pane.rows_paged(before.cursor, page, down);
        let effects = self.move_selection(|selection, rows| selection::page(selection, rows, by));
        // Up to a tall line, its end comes first.
        let pane = self.pane_mut(self.current_pane());
        if !down && let Some(paged) = pane.offset_paged(offset, page, down) {
            pane.offset = paged;
        }
        effects
    }

    /// Selects the start of the file after or before the selected one, as the fork's `nextFile`
    /// and `prevFile`, bringing the file to the top unless it is in view already.
    fn go_to_file(&mut self, forward: bool) -> Vec<Effect> {
        let page = self.page(self.current_pane());
        let pane = self.pane_mut(self.current_pane());
        let Some(selection) = pane.selection else {
            return vec![];
        };
        let rows = pane.select_rows();
        let Some(start) = selection::file_start(&rows, selection.cursor, forward) else {
            return vec![];
        };
        if let Some(shown) = &pane.shown {
            let top = shown.top(start);
            if !(pane.offset..pane.offset + page).contains(&top) {
                pane.offset = top.min(shown.height().saturating_sub(page));
            }
        }
        pane.left = 0;
        let selection = selection::at_file(selection, &rows, start);
        pane.once_read = None;
        // In hunk mode the file's first change may be further down than the page.
        pane.select(selection, page)
    }

    /// The pane that what acts on a diff acts on: the focused one, or the upper one shown from a
    /// side panel.
    pub(super) fn current_pane(&self) -> PaneId {
        self.focused_pane().unwrap_or_else(|| self.main_view_pane())
    }

    pub(super) fn scroll(&mut self, pane: PaneId, scroll: Scroll) -> Vec<Effect> {
        let page = self.page(pane);
        if self.review_page().is_some() {
            let rows = view::review_page_rows(self).len();
            self.reviews.offset = scroll.apply(self.reviews.offset, page, rows);
            return vec![];
        }
        if pane == PaneId::Main
            && self.diffs_files()
            && let Some(merge) = self.conflicts.shown_mut()
        {
            let rows = merge.picker.lines().len();
            merge.offset = scroll.apply(merge.offset, page, rows);
            return vec![];
        }
        let pane = self.pane_mut(pane);
        pane.once_read = None;
        match scroll {
            Scroll::Up(rows) => {
                pane.scroll_up(rows);
                vec![]
            }
            Scroll::Down(rows) => pane.scroll_down(rows, page),
        }
    }

    /// Gives the focus back to the side panel, and the renderer back to the one being browsed
    /// with if focusing the main pane switched it.
    pub(super) fn leave_main(&mut self) -> Vec<Effect> {
        if self.release_main() {
            self.show_selected_diff()
        } else {
            vec![]
        }
    }

    /// Takes the focus from the main pane, returning whether it had it.
    pub(super) fn release_main(&mut self) -> bool {
        if !self.main_focused() {
            return false;
        }
        self.focus = Focus::SidePanel;
        self.reviews.going_to = None;
        // The diff of a commit as it was isn't rendered again, so it wouldn't be taken up.
        if !self.diffs_files() {
            self.carry_on = None;
        }
        if let Some(browsing) = self.renderer.browsing.take() {
            self.renderer.picked = browsing;
        }
        true
    }

    /// As the main pane takes focus with a renderer that can't be acted on, switches to
    /// `git.focusedDiffRenderer` if that one can.
    pub(super) fn switch_to_focused_renderer(&mut self) {
        if self.renderer.browsing.is_some() || self.can_be_acted_on(self.renderer.picked) {
            return;
        }
        let focused_name = &self.config.git.focused_diff_renderer;
        let focused = self.config.git.diff_renderers.iter().position(|renderer| {
            !focused_name.is_empty() && renderer.display_name() == focused_name
        });
        if let Some(focused) = focused.filter(|&focused| self.speaks(focused)) {
            self.renderer.browsing = Some(self.renderer.picked);
            self.renderer.picked = focused;
        }
    }

    pub(super) fn cycle_renderers(&mut self, step: usize) -> Vec<Effect> {
        let renderers = &self.config.git.diff_renderers;
        if renderers.len() <= 1 {
            let toast = "No other diff renderers configured".into();
            return vec![self.toast(toast, status::Kind::ErrorToast)];
        }
        self.renderer.picked = (self.renderer.picked + step) % renderers.len();
        self.renderer.browsing = None;
        let name =
            renderers
                .get(self.renderer.picked)
                .map_or("(default)", |renderer| match renderer.display_name() {
                    "" if renderer.kind == DiffRendererKind::ExtDiff => "(external diff)",
                    "" => "(default)",
                    name => name,
                });
        let toast = format!(
            "Diff renderer: {name} ({} of {})",
            self.renderer.picked + 1,
            renderers.len()
        );
        let mut effects = vec![self.toast(toast, status::Kind::Toast)];
        effects.extend(self.show_selected_diff());
        effects
    }

    pub(super) fn renderer_probed(&mut self, renderer: usize, speaks: bool) -> Vec<Effect> {
        self.renderer.speaks_osc1717.insert(renderer, speaks);
        if !self.main_focused() {
            return vec![];
        }
        self.switch_to_focused_renderer();
        self.show_selected_diff()
    }

    fn speaks(&self, renderer: usize) -> bool {
        self.renderer.speaks_osc1717.get(&renderer) == Some(&true)
    }

    /// Whether the rows the renderer draws can be traced back to the diff: git's own diff
    /// describes itself, and anything else has to say so in OSC 1717 records.
    fn can_be_acted_on(&self, renderer: usize) -> bool {
        match self.config.git.diff_renderers.get(renderer) {
            None => true,
            Some(DiffRenderer {
                kind: DiffRendererKind::RawGit,
                args,
                ..
            }) if args.is_empty() => true,
            Some(_) => self.speaks(renderer),
        }
    }

    /// The renderer to draw with: the picked one, or git's own diff while the main pane has
    /// focus and the picked one can't be acted on.
    pub(super) fn rendering_renderer(&self) -> Option<usize> {
        if self.config.git.diff_renderers.is_empty()
            || (self.main_focused() && !self.can_be_acted_on(self.renderer.picked))
        {
            None
        } else {
            Some(self.renderer.picked)
        }
    }

    /// Scrolls `pane` to the diff of the file a diffstat entry names, once the rendering is
    /// read to its end: the diffstat is on screen only at the top of the diff, so the file is
    /// nearly always further down than has been read.
    pub(super) fn jump_to_file(&mut self, pane: PaneId, entry: &str) -> Vec<Effect> {
        let shown = self.pane_mut(pane);
        shown.jump_to = Some(entry.to_owned());
        if shown.shown.as_ref().is_some_and(|shown| shown.done) {
            return self.finish_jump(pane);
        }
        vec![self.pane_mut(pane).read_all()]
    }

    /// Opens the file of the selected row of the focused pane in the editor, at its line.
    pub(super) fn edit_line(&self) -> Vec<Effect> {
        let pane = self.pane(self.current_pane());
        let (Some(selection), Some(shown)) = (pane.selection, &pane.shown) else {
            return vec![];
        };
        match poorgit_diff::line_to_edit(&shown.diff_lines(), selection.cursor) {
            Some((path, line)) => self.edit_file_of_diff(self.current_pane(), path, line),
            None => vec![],
        }
    }

    /// Opens the file at `path` of `pane`'s diff in the editor, at a line of the diff if given.
    pub(super) fn edit_file_of_diff(
        &self,
        pane: PaneId,
        path: &str,
        line: Option<u32>,
    ) -> Vec<Effect> {
        let Some(shown) = &self.pane(pane).shown else {
            return vec![];
        };
        let version = match &shown.diff.request.source {
            Source::Side(DiffSide::Staged) => FileVersion::Index,
            Source::CommitRange { last, .. } => FileVersion::Commit(last.clone()),
            source => self
                .patch_commit(source)
                .map_or(FileVersion::WorkingTree, |hash| {
                    FileVersion::Commit(hash.to_owned())
                }),
        };
        vec![Effect::Edit {
            paths: vec![path.to_owned()],
            line,
            diff: Some(self.of_diff(version)),
        }]
    }

    /// Opens the diff of what is selected in the user's diff tool, the unstaged changes of a file
    /// that has staged ones too.
    pub(super) fn open_diff_tool(&mut self) -> Vec<Effect> {
        let pane = if self.sides.unstaged {
            PaneId::Main
        } else {
            PaneId::Secondary
        };
        let Some(request) = self.pane(pane).latest_request() else {
            return self.refuse("There is no diff to open");
        };
        let is_of_one_file = !request.paths.is_empty()
            && self.focused_node().is_some_and(|node| node.file.is_some());
        vec![Effect::GiveTerminal(TerminalUser::DiffTool {
            source: request.source.clone(),
            paths: request.paths.clone(),
            is_of_one_file,
        })]
    }

    fn finish_jump(&mut self, pane: PaneId) -> Vec<Effect> {
        let Some(entry) = self.pane_mut(pane).jump_to.take() else {
            return vec![];
        };
        let Some(shown) = &self.pane(pane).shown else {
            return vec![];
        };
        let lines = shown.diff_lines();
        let mut seen = HashSet::new();
        let (paths, rows): (Vec<&str>, Vec<usize>) = lines
            .iter()
            .enumerate()
            .flat_map(|(row, lines)| lines.iter().map(move |line| (line.path.as_str(), row)))
            .filter(|(path, _)| seen.insert(*path))
            .unzip();
        match diffstat::file_named(&entry, &paths).and_then(|index| rows.get(index)) {
            Some(&row) => {
                self.pane_mut(pane).scroll_to(row);
                vec![]
            }
            None => {
                let toast = format!("This diff has no file named '{entry}'");
                vec![self.toast(toast, status::Kind::ErrorToast)]
            }
        }
    }

    /// Renders the selected node's unstaged changes in the main pane and its staged ones in the
    /// secondary pane, those that are shown and aren't being rendered already.
    pub(super) fn show_selected_diff(&mut self) -> Vec<Effect> {
        self.diff_width = self.areas().main.width;
        if let Some((from, to)) = self.compared_range() {
            let source = between(from, to);
            let renderer = self.rendering_renderer();
            let paths = self.filtered_path().cloned().into_iter().collect();
            return self.show_in_main(Some((BString::default(), paths, source)), renderer);
        }
        match self.view(self.focused) {
            View::Commits
            | View::CommitFiles
            | View::Reflog
            | View::BranchCommits
            | View::ReviewCommits => {
                return self.show_selected_commit();
            }
            View::LocalBranches | View::Remotes | View::RemoteBranches | View::Tags => {
                return self.show_selected_branch();
            }
            View::PullRequests | View::ReviewFiles => return self.show_selected_review(),
            View::Stash => {
                let renderer = self.rendering_renderer();
                let shown = self
                    .stash
                    .selected_index()
                    .map(|index| (BString::default(), Vec::new(), Source::Stash(index)));
                return self.show_in_main(shown, renderer);
            }
            // A worktree or submodule has no diff to show.
            View::Worktrees | View::Submodules => return self.show_in_main(None, None),
            View::Status if self.shows_all_branches_log() => {
                let commands = self.all_branches_logs();
                let command = commands.get(self.all_branches_log.index).copied();
                let shown = command.map(|command| {
                    let source = Source::AllBranchesLog(command.map(str::to_owned));
                    (BString::default(), Vec::new(), source)
                });
                return self.show_in_main(shown, None);
            }
            View::Status | View::Files => {}
        }
        let renderer = self.rendering_renderer();
        // As lazygit, a file git wrote conflict markers into shows them to resolve.
        let conflicted = self
            .selected_node()
            .and_then(|node| node.file.as_ref())
            .filter(|file| file.has_inline_merge_conflicts())
            .map(|file| file.path.to_string())
            .filter(|path| !self.conflicts.is_unmarked(path));
        if let Some(path) = conflicted {
            if (self.conflicts.shown()).is_some_and(|merge| merge.picker.path != path) {
                self.conflicts.stop_showing();
            }
            self.sides = Sides {
                unstaged: true,
                staged: false,
            };
            let mut effects = self.main.clear();
            effects.extend(self.secondary.clear());
            effects.push(Effect::Core(Command::LoadConflicts(path)));
            return effects;
        }
        self.conflicts.stop_showing();
        let Some(node) = self.selected_node() else {
            self.sides = Sides::default();
            let mut effects = self.main.clear();
            effects.extend(self.secondary.clear());
            return effects;
        };
        let path = node.path().to_owned();
        let paths: Arc<[BString]> = self.files.tree.diff_paths(node).into();
        let version = self.files.tree.version(path.as_ref());
        let unstaged = node.unstaged_side();
        let sides = Sides {
            unstaged: node.files().any(File::has_unstaged_changes),
            staged: node.files().any(File::has_staged_changes),
        };
        self.sides = sides;
        // Set once the sides are known, which decide whether the panes are side by side.
        let section = layout::inner(self.areas().main);
        let request = |side, pane| DiffRequest {
            path: path.clone(),
            paths: paths.clone(),
            source: Source::Side(side),
            renderer,
            columns: self
                .pane_area(pane)
                .map_or(section.width, |area| layout::inner(area).width)
                .max(1),
            // The whole window's height rather than the pane's, which changes as the staged pane
            // fits its content, and would render again each time.
            rows: section.height.max(1),
            settings: DiffSettings::from(&self.config.git),
            in_order: false,
            generated: poorgit_core::GeneratedFiles::Show,
            version,
        };
        let requests = [
            request(unstaged, PaneId::Main),
            request(DiffSide::Staged, PaneId::Secondary),
        ];
        self.follow_focus_into_a_workable_pane();
        let mut effects = Vec::new();
        for (pane, request) in PaneId::ALL.into_iter().zip(requests) {
            let page = self.page(pane);
            effects.extend(if self.shows(pane) {
                self.pane_mut(pane).render(request, page)
            } else {
                self.pane_mut(pane).clear()
            });
        }
        effects
    }

    /// The commands that show the log of all branches, as lazygit's `allBranchesLogCandidates`, or
    /// only `None`, for poorgit's own, if the config has none.
    fn all_branches_logs(&self) -> Vec<Option<&str>> {
        let mut seen = HashSet::new();
        let commands = self.config.git.all_branches_log_cmds.iter();
        let commands: Vec<Option<&str>> = commands
            .map(String::as_str)
            .filter(|command| !command.is_empty() && seen.insert(*command))
            .map(Some)
            .collect();
        if commands.is_empty() {
            vec![None]
        } else {
            commands
        }
    }

    /// Whether the status panel has focus and shows the log of all branches.
    pub(super) fn shows_all_branches_log(&self) -> bool {
        self.focused == Panel::Status
            && (self.all_branches_log.is_asked_for
                || self.config.gui.status_panel_view == StatusPanelView::AllBranchesLog)
    }

    /// Shows the log of all branches, or if it is shown, the next or previous of them.
    pub(super) fn show_all_branches_log(&mut self, backward: bool) -> Vec<Effect> {
        if self.shows_all_branches_log() {
            let count = self.all_branches_logs().len();
            let step = if backward { count - 1 } else { 1 };
            self.all_branches_log.index = (self.all_branches_log.index + step) % count;
        }
        self.all_branches_log.is_asked_for = true;
        self.show_selected_diff()
    }

    /// Shows the changes to generated files in the diff between commits that the main pane has, or
    /// leaves them out again.
    pub(super) fn toggle_generated(&mut self) -> Vec<Effect> {
        let Some(range) = (self.main.latest_request()).and_then(|request| request.source.range())
        else {
            return self.refuse(
                "Generated files are only left out of the diffs of pull requests, ranges of \
                 commits and the files of a commit",
            );
        };
        self.generated_shown =
            Some(range).filter(|range| self.generated_shown.as_ref() != Some(range));
        self.show_selected_diff()
    }

    /// Gives the session the settings of diffs, for what it reads itself.
    fn set_diff_settings(&self) -> Effect {
        let settings = DiffSettings::from(&self.config.git);
        Effect::Core(Command::SetDiffSettings(settings))
    }

    /// Refuses `what` with no context to place a patch by, naming the key that adds context.
    pub(super) fn refuse_without_context(&mut self, what: &str) -> Vec<Effect> {
        let increase = self
            .config
            .keybinding
            .universal
            .increase_context_in_diff_view
            .first()
            .map_or_else(String::new, ToString::to_string);
        self.refuse(format!(
            "{what} is not possible with a diff context size of 0. Increase the context using \
             '{increase}'."
        ))
    }

    fn how_to_show_generated(&self) -> String {
        let key = &self
            .config
            .keybinding
            .universal
            .toggle_generated_in_diff_view;
        match key.first() {
            Some(key) => format!("press {key} to show them"),
            None => "set a key for toggleGeneratedInDiffView to show them".to_owned(),
        }
    }

    /// Renders `shown`, the path selected, the paths to limit the diff to, and what it is shown
    /// from, in the main pane alone, or nothing.
    pub(super) fn show_in_main(
        &mut self,
        shown: Option<(BString, Vec<BString>, Source)>,
        renderer: Option<usize>,
    ) -> Vec<Effect> {
        let section = layout::inner(self.areas().main);
        self.sides = Sides {
            unstaged: true,
            staged: false,
        };
        let mut effects = self.secondary.clear();
        let Some((path, paths, source)) = shown else {
            effects.extend(self.main.clear());
            return effects;
        };
        let gutter = self.gutter_width(&source);
        let generated = (source.range())
            .filter(|range| self.generated_shown.as_ref() != Some(range))
            .map_or(poorgit_core::GeneratedFiles::Show, |_| {
                poorgit_core::GeneratedFiles::Hide {
                    hint: self.how_to_show_generated(),
                }
            });
        // Not a commit's in its panel, where moving through them would ask for the order of each.
        let is_whole_review = paths.is_empty()
            && matches!(
                self.view(self.focused),
                View::PullRequests | View::ReviewFiles
            );
        let request = DiffRequest {
            path,
            paths: paths.into(),
            source,
            renderer,
            columns: section.width.saturating_sub(gutter).max(1),
            rows: section.height.max(1),
            settings: DiffSettings::from(&self.config.git),
            in_order: is_whole_review && self.commit_tree_options().layout == Layout::Ordered,
            generated,
            version: None,
        };
        effects.extend(self.line_counts.want(&request).map(Effect::Core));
        let page = self.page(PaneId::Main);
        effects.extend(self.main.render(request, page));
        effects
    }

    /// Until a diff pane has a line to select, its items are its lines. A diff with nothing to
    /// select is scrolled instead.
    pub(super) fn step_in_pane(&mut self, down: bool) -> Vec<Effect> {
        match self.pane(self.current_pane()).selection {
            Some(_) => self.step_through_diff(down),
            None if down => self.scroll(self.current_pane(), Scroll::Down(1)),
            None => self.scroll(self.current_pane(), Scroll::Up(1)),
        }
    }

    pub(super) fn leave_selection(&mut self) -> Vec<Effect> {
        let pane = self.pane_mut(self.current_pane());
        let Some(selection) = pane.selection.and_then(selection::escape) else {
            return self.leave_main();
        };
        pane.selection = Some(selection);
        vec![]
    }

    /// As the fork's `ContextLinesController`, the diffs render again, keeping their places.
    pub(super) fn change_context(&mut self, by: i32) -> Vec<Effect> {
        let git = &mut self.config.git;
        git.diff_context_size = git.diff_context_size.saturating_add_signed(by);
        let toast = format!("Changed diff context size to {}", git.diff_context_size);
        let mut effects = vec![
            self.toast(toast, status::Kind::Toast),
            self.set_diff_settings(),
        ];
        effects.extend(self.show_selected_diff());
        effects
    }

    /// As lazygit's `RenameSimilarityThresholdController`, but the files are read again wherever
    /// focus is, for them to agree with the setting once they are shown.
    pub(super) fn change_rename_threshold(&mut self, by: i32) -> Vec<Effect> {
        if self.patch.is_some() {
            return self.refuse(
                "The rename similarity threshold can't change while you build a custom patch, as a \
                 rename in it could become two files",
            );
        }
        let git = &mut self.config.git;
        let threshold = git.rename_similarity_threshold.saturating_add_signed(by);
        git.rename_similarity_threshold = threshold.clamp(5, 100);
        let toast = format!(
            "Changed rename similarity threshold to {}%",
            git.rename_similarity_threshold
        );
        let mut effects = vec![
            self.toast(toast, status::Kind::Toast),
            self.set_diff_settings(),
        ];
        effects.extend(self.reload_commit_files());
        effects.extend(self.reviews.list_files_again().map(Effect::Core));
        effects.extend(self.show_selected_diff());
        effects
    }

    /// As the fork's `ToggleWhitespaceAction`, the diffs render again, keeping their places.
    pub(super) fn toggle_whitespace(&mut self) -> Vec<Effect> {
        let git = &mut self.config.git;
        git.ignore_whitespace_in_diff_view = !git.ignore_whitespace_in_diff_view;
        let mut effects = vec![self.set_diff_settings()];
        effects.extend(self.show_selected_diff());
        effects
    }

    pub(super) fn scroll_main(&mut self, down: bool) -> Vec<Effect> {
        let rows = self.config.gui.scroll_height;
        let scroll = if down {
            Scroll::Down(rows)
        } else {
            Scroll::Up(rows)
        };
        self.scroll(self.current_pane(), scroll)
    }

    pub(super) fn consumers_found(
        &mut self,
        request: ConsumersRequest,
        report: Result<Consumers, String>,
    ) {
        self.statuses.stop(FINDING_CONSUMERS);
        match report {
            Ok(report) => {
                // Found further from the ones shown.
                if matches!(self.popups.shown(), Some(Popup::Consumers(_))) {
                    self.popups.close();
                }
                self.open(Popup::Consumers(ConsumersPopup::new(request, report)));
            }
            Err(error) => self.notice = Some(error),
        }
    }

    pub(super) fn comment_not_written(&mut self, error: String) {
        match self.unsent.take_if(|unsent| unsent.for_agent.is_some()) {
            Some(text_box) => self.open(Popup::TextBox(TextBox {
                failed: Some(error),
                ..text_box
            })),
            None => self.alert(error),
        }
    }

    pub(super) fn agents_found(&mut self, found: Agents) {
        self.statuses.stop(FINDING_AGENTS);
        let problems = found.problems.join("; ");
        if let Some(comment) = self.unaddressed.take() {
            self.open_agents_menu(comment, found);
        }
        if !problems.is_empty() {
            self.notice = Some(problems);
        }
    }

    pub(super) fn comment_sent(
        &mut self,
        comment: AgentComment,
        to: &str,
        result: Result<Delivery, String>,
    ) -> Vec<Effect> {
        self.statuses.stop(SENDING_COMMENT);
        if result.is_ok() {
            self.forget_draft(&comment);
        }
        let toast = match result {
            Ok(Delivery::Sent) => format!("Comment sent to {to}"),
            Ok(Delivery::Pasted) => {
                format!("Comment pasted into {to}: press enter there to send it")
            }
            Err(error) => {
                self.alert(error);
                // Offered again once the error is read, rather than losing the comment.
                return vec![self.find_agents(comment)];
            }
        };
        vec![self.toast(toast, status::Kind::Toast)]
    }

    /// The keys of a focused diff pane.
    pub(super) fn pane_keys(&self) -> Vec<ViewKey<'_>> {
        let keys = &self.config.keybinding;
        let universal = &keys.universal;
        let pane = self.pane(self.current_pane());
        let selects = pane.selection.is_some();
        let of_files = self.diffs_files();
        let of_patch = self.patch_source(PaneId::Main).is_some();
        let of_commits = self.shows_commit_diff();
        let has_entities = pane.has_entities();
        let has_consumers = has_entities
            && (pane.shown.as_ref())
                .and_then(|shown| shown.diff.request.renderer)
                .and_then(|renderer| self.config.git.diff_renderers.get(renderer))
                .is_some_and(|renderer| !renderer.consumers_command.trim().is_empty());
        let named = |action, is_named: bool| is_named.then(|| self.describe(action)).flatten();

        let mut pane_keys = vec![(
            &universal.toggle_panel,
            Action::Navigate(Navigation::TogglePanel),
            (self.shows(PaneId::Secondary)).then_some("Switch diff pane"),
        )];
        if self.is_reviewing() {
            pane_keys.push((
                &universal.go_into,
                Action::Review(ReviewAction::ReadComments),
                selects.then_some("Read comments"),
            ));
            if self.view(self.focused) == View::ReviewFiles {
                pane_keys.push((
                    &universal.select,
                    Action::Review(ReviewAction::ToggleFileViewed),
                    Some("Toggle viewed"),
                ));
            }
            pane_keys.extend([
                (
                    &keys.main.comment,
                    Action::Review(ReviewAction::Comment),
                    selects.then_some("Comment"),
                ),
                (
                    &universal.remove,
                    Action::Review(ReviewAction::DeleteComment),
                    selects.then_some("Delete comment"),
                ),
            ]);
        }
        pane_keys.push((
            &keys.main.toggle_select_hunk,
            Action::Navigate(Navigation::Select(Move::ToggleHunk)),
            self.select_mode_hint(),
        ));
        if self.is_reviewing() {
            pane_keys.extend([
                (
                    &keys.branches.submit_review,
                    Action::Review(ReviewAction::Submit),
                    selects.then_some("Submit review"),
                ),
                (
                    &keys.branches.merge_pull_request,
                    Action::PullRequest(PullRequestAction::Merge),
                    None,
                ),
                (
                    &keys.branches.show_changes_since,
                    Action::Review(ReviewAction::ChangesSince),
                    Some("Changes since"),
                ),
            ]);
        }
        if self.view(self.focused) != View::ReviewFiles {
            pane_keys.push((
                &universal.select,
                Action::Diff(DiffAction::Stage),
                named(Action::Diff(DiffAction::Stage), of_files || of_patch),
            ));
        }
        if of_files || of_patch || of_commits {
            // In the staged pane it does what staging's key does.
            let discards = self.current_pane() == PaneId::Main;
            pane_keys.push((
                &universal.remove,
                Action::Diff(DiffAction::DiscardLines),
                named(Action::Diff(DiffAction::DiscardLines), discards),
            ));
        }
        pane_keys.extend([
            (
                &keys.main.stage_entity,
                Action::Diff(DiffAction::StageEntity),
                named(
                    Action::Diff(DiffAction::StageEntity),
                    of_files && has_entities,
                ),
            ),
            (
                &keys.main.stage_change_unit,
                Action::Diff(DiffAction::StageChangeUnit),
                named(
                    Action::Diff(DiffAction::StageChangeUnit),
                    of_files && has_entities,
                ),
            ),
            (
                &keys.main.show_consumers,
                Action::Diff(DiffAction::ShowConsumers),
                has_consumers.then_some("Show consumers"),
            ),
        ]);
        if !self.is_reviewing() {
            pane_keys.push((
                &keys.main.comment,
                Action::Review(ReviewAction::Comment),
                Some("Comment to agent"),
            ));
        }
        pane_keys.extend([
            (
                &universal.copy_to_clipboard,
                Action::Copy(CopyAction::DiffLines),
                None,
            ),
            (&universal.edit, Action::Diff(DiffAction::EditLine), None),
        ]);
        pane_keys.extend(
            [
                (&keys.main.prev_hunk, Move::PrevHunk),
                (&keys.main.next_hunk, Move::NextHunk),
                (&keys.main.prev_file, Move::PrevFile),
                (&keys.main.next_file, Move::NextFile),
                (&universal.toggle_range_select, Move::ToggleRange),
                (&universal.range_select_up, Move::ExtendUp),
                (&universal.range_select_down, Move::ExtendDown),
            ]
            .map(|(binding, to)| (binding, Action::Navigate(Navigation::Select(to)), None)),
        );
        if of_files {
            // As in lazygit, the files' diff commits as the files panel does.
            let commit_keys = self.commit_keys();
            pane_keys.extend(commit_keys.map(|(binding, action, _)| (binding, action, None)));
        }
        if self.review_tab().is_some() {
            pane_keys.extend([
                (
                    &universal.next_tab,
                    Action::Navigate(Navigation::NextTab),
                    None,
                ),
                (
                    &universal.prev_tab,
                    Action::Navigate(Navigation::PrevTab),
                    None,
                ),
            ]);
        }
        if of_commits {
            pane_keys.push((
                &keys.commits.open_pull_request_in_browser,
                Action::PullRequest(PullRequestAction::OpenAtLine),
                None,
            ));
        }
        pane_keys
    }

    /// The select toggle's hint in the options bar while a diff pane has a selection: what it
    /// does, or where the renderer states entities, which of its three ways the selection is
    /// made.
    fn select_mode_hint(&self) -> Option<&'static str> {
        let pane = self.pane(self.current_pane());
        let mode = pane.selection.filter(|_| self.main_focused())?.mode;
        Some(match mode {
            _ if !pane.has_entities() => match mode {
                selection::Mode::Hunk { .. } => "Select line-by-line",
                _ => "Select hunks",
            },
            selection::Mode::Hunk {
                blocks: selection::Blocks::Entities,
                ..
            } => "Selecting entities",
            selection::Mode::Hunk { .. } => "Selecting change units",
            _ => "Selecting lines",
        })
    }
}

/// Offers to give `agent` the comment.
pub(super) fn agent_item(agent: Agent, section: &'static str, comment: AgentComment) -> MenuItem {
    const NAME_WIDTH: usize = 40;
    let mut label = shorten(&agent.name, NAME_WIDTH);
    if let Some(folder) = agent.folder() {
        label.push_str(&format!(" in {folder}"));
    }
    let pasted = matches!(agent.via, Via::Tmux { .. }).then_some("pasted, you press enter");
    let notes: Vec<&str> = agent.status.as_deref().into_iter().chain(pasted).collect();
    if !notes.is_empty() {
        label.push_str(&format!(" ({})", notes.join(", ")));
    }
    MenuItem {
        label,
        keys: Vec::new(),
        section: Some(section),
        then: Chosen::SendComment { agent, comment },
    }
}

#[cfg(test)]
mod tests;

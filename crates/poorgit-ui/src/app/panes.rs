//! The diff panes: what they show, selecting in them, and what is done with the selection.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use poorgit_agents::{Agent, Agents, Comment as AgentComment, Delivery, Via};
use poorgit_config::{DiffRenderer, DiffRendererKind, ScreenMode, SplitDiff, StatusPanelView};
use poorgit_core::{
    AgentCommand, Change, Command, DiffRequest, DiffSelection, DiffSettings, DiscardOp,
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
    Action, App, Effect, FINDING_AGENTS, FINDING_CONSUMERS, Move, NO_ENTITY, SENDING_COMMENT,
    STILL_READING, TerminalUser, View,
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

impl App {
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
        if self.main_focused
            && self.focused_pane == pane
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
        if self.screen_mode == ScreenMode::Full && self.main_focused {
            return (pane == self.focused_pane).then_some(section);
        }
        let [main, secondary] = if self.side_by_side() {
            layout::split(section, Direction::Horizontal, [Size::Weight(1); 2])
        } else {
            let gui = &self.config.gui;
            let weights = PaneId::ALL.map(|pane| {
                if gui.expand_focused_main_pane && self.main_focused && self.focused_pane == pane {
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
        let selection = shown.selection.filter(|selection| {
            self.main_focused && self.focused_pane == pane && selection.selects_blocks()
        })?;
        let rows = shown.shown.as_ref()?.diff.rows();
        let records: Vec<_> = rows.iter().map(|row| &row.records).collect();
        poorgit_diff::entity_breadcrumb_at(&records, selection.cursor).map(str::to_owned)
    }

    /// How many rows `pane` shows at once.
    pub(super) fn page(&self, pane: PaneId) -> usize {
        self.pane_area(pane)
            .map_or(1, |area| usize::from(layout::inner(area).height).max(1))
    }

    pub(super) fn switch_pane(&mut self) {
        let other = self.focused_pane.other();
        if self.shows(other) {
            let user_blocks = match self.pane(self.focused_pane).selection {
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
            self.focused_pane = other;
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
        self.focused_pane = pane;
        let effects = if self.main_focused {
            vec![]
        } else {
            self.main_focused = true;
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
        let id = self.focused_pane;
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
        let id = self.focused_pane;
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
        let selection = self.pane(self.focused_pane).selection;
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
        if self.focused_pane == PaneId::Secondary {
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
        let pane = self.pane(self.focused_pane);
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
        let shown = self.pane(self.focused_pane).shown.as_ref()?;
        let index = shown.diff.request.renderer?;
        let renderer = self.config.git.diff_renderers.get(index)?;
        can(renderer).then_some(index)
    }

    fn consumers_request(&self) -> Result<ConsumersRequest, &'static str> {
        let pane = self.pane(self.focused_pane);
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
        let id = self.focused_pane;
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
        let id = self.focused_pane;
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
        let pane = self.pane(self.focused_pane);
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
        let focused = self.main_focused && self.focused_pane == pane;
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
        let before = self.pane(self.focused_pane).selection;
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
        let pane = self.pane_mut(self.focused_pane);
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
        let page = self.page(self.focused_pane);
        let pane = self.pane_mut(self.focused_pane);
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
        let page = self.page(self.focused_pane);
        let pane = self.pane_mut(self.focused_pane);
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
        let pane = self.pane_mut(self.focused_pane);
        if !down && let Some(paged) = pane.offset_paged(offset, page, down) {
            pane.offset = paged;
        }
        effects
    }

    /// Selects the start of the file after or before the selected one, as the fork's `nextFile`
    /// and `prevFile`, bringing the file to the top unless it is in view already.
    fn go_to_file(&mut self, forward: bool) -> Vec<Effect> {
        let page = self.page(self.focused_pane);
        let pane = self.pane_mut(self.focused_pane);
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

    /// The pane the scroll keys scroll: the focused one, or the upper one shown from a side panel.
    fn scrolled_pane(&self) -> PaneId {
        if self.main_focused {
            self.focused_pane
        } else {
            self.main_view_pane()
        }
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
            && let Some(merge) = &mut self.merge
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
        if !self.main_focused {
            return false;
        }
        self.main_focused = false;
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
        if !self.main_focused {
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
            || (self.main_focused && !self.can_be_acted_on(self.renderer.picked))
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
        let pane = self.pane(self.focused_pane);
        let (Some(selection), Some(shown)) = (pane.selection, &pane.shown) else {
            return vec![];
        };
        match poorgit_diff::line_to_edit(&shown.diff_lines(), selection.cursor) {
            Some((path, line)) => self.edit_file_of_diff(self.focused_pane, path, line),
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
            View::Commits | View::CommitFiles | View::Reflog | View::BranchCommits => {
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
            .filter(|path| self.unmarked.as_ref() != Some(path));
        if let Some(path) = conflicted {
            if self
                .merge
                .as_ref()
                .is_none_or(|merge| merge.picker.path != path)
            {
                self.merge = None;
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
        self.merge = None;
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
        match self.pane(self.focused_pane).selection {
            Some(_) => self.step_through_diff(down),
            None if down => self.scroll(self.focused_pane, Scroll::Down(1)),
            None => self.scroll(self.focused_pane, Scroll::Up(1)),
        }
    }

    pub(super) fn leave_selection(&mut self) -> Vec<Effect> {
        let pane = self.pane_mut(self.focused_pane);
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
        self.scroll(self.scrolled_pane(), scroll)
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
        let pane = self.pane(self.focused_pane);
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
            Action::TogglePanel,
            (self.shows(PaneId::Secondary)).then_some("Switch diff pane"),
        )];
        if self.is_reviewing() {
            pane_keys.push((
                &universal.go_into,
                Action::ReadComments,
                selects.then_some("Read comments"),
            ));
            if self.view(self.focused) == View::ReviewFiles {
                pane_keys.push((
                    &universal.select,
                    Action::ToggleFileViewed,
                    Some("Toggle viewed"),
                ));
            }
            pane_keys.extend([
                (
                    &keys.main.comment,
                    Action::Comment,
                    selects.then_some("Comment"),
                ),
                (
                    &universal.remove,
                    Action::DeleteComment,
                    selects.then_some("Delete comment"),
                ),
            ]);
        }
        pane_keys.push((
            &keys.main.toggle_select_hunk,
            Action::Select(Move::ToggleHunk),
            self.select_mode_hint(),
        ));
        if self.is_reviewing() {
            pane_keys.extend([
                (
                    &keys.branches.submit_review,
                    Action::SubmitReview,
                    selects.then_some("Submit review"),
                ),
                (
                    &keys.branches.merge_pull_request,
                    Action::MergePullRequest,
                    None,
                ),
                (
                    &keys.branches.show_changes_since,
                    Action::ChangesSince,
                    Some("Changes since"),
                ),
            ]);
        }
        if self.view(self.focused) != View::ReviewFiles {
            pane_keys.push((
                &universal.select,
                Action::Stage,
                named(Action::Stage, of_files || of_patch),
            ));
        }
        if of_files || of_patch || of_commits {
            // In the staged pane it does what staging's key does.
            let discards = self.focused_pane == PaneId::Main;
            pane_keys.push((
                &universal.remove,
                Action::DiscardLines,
                named(Action::DiscardLines, discards),
            ));
        }
        pane_keys.extend([
            (
                &keys.main.stage_entity,
                Action::StageEntity,
                named(Action::StageEntity, of_files && has_entities),
            ),
            (
                &keys.main.stage_change_unit,
                Action::StageChangeUnit,
                named(Action::StageChangeUnit, of_files && has_entities),
            ),
            (
                &keys.main.show_consumers,
                Action::ShowConsumers,
                has_consumers.then_some("Show consumers"),
            ),
        ]);
        if !self.is_reviewing() {
            pane_keys.push((
                &keys.main.comment,
                Action::Comment,
                Some("Comment to agent"),
            ));
        }
        pane_keys.extend([
            (&universal.copy_to_clipboard, Action::CopyDiffLines, None),
            (&universal.edit, Action::EditLine, None),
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
            .map(|(binding, to)| (binding, Action::Select(to), None)),
        );
        if of_files {
            // As in lazygit, the files' diff commits as the files panel does.
            let commit_keys = self.commit_keys();
            pane_keys.extend(commit_keys.map(|(binding, action, _)| (binding, action, None)));
        }
        if self.review_tab().is_some() {
            pane_keys.extend([
                (&universal.next_tab, Action::NextTab, None),
                (&universal.prev_tab, Action::PrevTab, None),
            ]);
        }
        if of_commits {
            pane_keys.push((
                &keys.commits.open_pull_request_in_browser,
                Action::OpenPullRequestAtLine,
                None,
            ));
        }
        pane_keys
    }

    /// The select toggle's hint in the options bar while a diff pane has a selection: what it
    /// does, or where the renderer states entities, which of its three ways the selection is
    /// made.
    fn select_mode_hint(&self) -> Option<&'static str> {
        let pane = self.pane(self.focused_pane);
        let mode = pane.selection.filter(|_| self.main_focused)?.mode;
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
mod tests {
    use poorgit_core::AgentEvent;
    use pretty_assertions::assert_eq;

    use super::*;
    use std::collections::BTreeMap;

    use poorgit_agents::{Delivery, Place};
    use poorgit_config::MainPanelSplitMode;
    use poorgit_core::{CommitOp, CountedDiff, Event, PaneFile, RebaseOp, Snapshot};
    use poorgit_diff::{ChangeLine, FileInPatch};
    use poorgit_git::{DiscardLoss, LineCounts, TodoCommand};
    use poorgit_term::Row;

    use crate::Config;
    use crate::app::tests::{
        EARLY, FILE1_DIFF, HUNK, TWO_ADDITIONS_AND_A_CHANGE, UNIT, UNVIEWED, added_prose, app_with,
        app_with_branches, app_with_commits, app_with_renderers, app_with_review_files, branch,
        commit_effect, commit_files_app, commit_popup, commits_panel, configured_app,
        confirm_title, consumers_app, consumers_popup, consumers_title, diff_app, diff_renderer,
        diff_request, edit, empty_app, empty_snapshot, entity_app, entity_app_showing, entity_rows,
        file, find_consumers, focused_on, forty_hunks, into_commit_file, key, log_render,
        menu_labels, mouse, pane_of, patch_status, pending_request, plain_rows, read, refresh,
        render_into, render_request, rendered, rendered_both_sides, renders, review_commits,
        row_text, rows, selected, selected_review_path, shown_status, side_of, snapshot, text_box,
        text_row, text_rows, type_text, wrapped_rows,
    };
    use crate::app::{Action, Message, Mouse};
    use crate::popup::CommitMessage;

    fn shown_text(app: &App) -> Option<String> {
        let main = app.main.shown.as_ref()?;
        Some(main.diff.rows().first()?.text.clone())
    }

    #[test]
    fn shows_a_rendering_once_it_fills_the_view() {
        let (mut app, effects) = app_with(vec![file(b" M", "a")]);
        let request = render_request(&effects);
        let page = app.page(PaneId::Main);
        rendered(&mut app, &request, 0, rows(page - 1, "a"), false);
        assert!(
            app.main.shown.is_none(),
            "too little to show without flashing"
        );
        rendered(&mut app, &request, page - 1, rows(1, "a"), false);
        assert_eq!(shown_text(&app), Some("a".into()));
        rendered(&mut app, &request, page, rows(3, "a"), true);
        assert_eq!(
            app.main.shown.as_ref().map(|main| main.diff.rows().len()),
            Some(page + 3)
        );
    }

    #[test]
    fn keeps_its_place_when_the_same_diff_renders_again() {
        let (mut app, effects) = app_with(vec![file(b" M", "a"), file(b" M", "b")]);
        let request = render_request(&effects);
        rendered(&mut app, &request, 0, rows(200, "old"), true);
        key(&mut app, "J");
        let offset = app.main.offset;
        assert!(offset > 0);
        let effects = app.update(Message::Core(Event::Refreshed(Ok(Box::new(
            empty_snapshot(vec![file(b" M", "a"), file(b" M", "b")]),
        )))));
        let again = render_request(&effects);
        app.update(Message::RenderSlow {
            pane: pane_of(&again),
            request: again.clone(),
        });
        assert_eq!(
            shown_text(&app),
            Some("old".into()),
            "no loading message for the same diff"
        );
        rendered(&mut app, &again, 0, rows(200, "new"), true);
        assert_eq!(
            (shown_text(&app), app.main.offset),
            (Some("new".into()), offset)
        );
    }

    #[test]
    fn says_it_is_loading_a_slow_new_diff() {
        let (mut app, effects) = app_with(vec![file(b" M", "a"), file(b" M", "b")]);
        rendered(&mut app, &render_request(&effects), 0, rows(200, "a"), true);
        key(&mut app, "J");
        let effects = key(&mut app, "j");
        let request = render_request(&effects);
        assert_eq!(
            shown_text(&app),
            Some("a".into()),
            "a stays until b is ready"
        );
        app.update(Message::RenderSlow {
            pane: pane_of(&request),
            request: request.clone(),
        });
        assert!(app.main.loading && app.main.shown.is_none());
        rendered(&mut app, &request, 0, rows(200, "b"), true);
        assert!(!app.main.loading);
        assert_eq!((shown_text(&app), app.main.offset), (Some("b".into()), 0));
    }

    /// A renderer saying in records what each row shows, below `banner` rows of its own.
    fn record_rows(diff: &[(String, String)], banner: usize) -> Vec<Row> {
        let banner = (0..banner).map(|_| text_row("rendered for you", Vec::new()));
        banner
            .chain(diff.iter().map(|(text, payload)| {
                text_row(text, osc1717e::parse(payload).into_iter().collect())
            }))
            .collect()
    }

    fn speaking_renderers() -> App {
        app_with_renderers(
            vec![
                diff_renderer("plain", DiffRendererKind::StdinFilter, "cat"),
                diff_renderer("banner", DiffRendererKind::StdinFilter, "cat"),
            ],
            "",
            &[true, true],
        )
    }

    #[test]
    fn keeps_the_line_on_its_screen_row_when_switching_renderers() {
        let mut app = speaking_renderers();
        let diff = forty_hunks(&[]);
        let shown = pending_request(&app);
        rendered(&mut app, &shown, 0, plain_rows(&diff, 0), true);
        app.main.offset = 100;
        let middle = 100 + app.page(PaneId::Main) / 2;
        let line = row_text(&app, middle);

        let banner = render_request(&key(&mut app, "|"));
        rendered(&mut app, &banner, 0, plain_rows(&diff, 3), true);
        // The banner pushed the whole diff three rows down, and the view came along.
        assert_eq!(app.main.offset, 103);
        assert_eq!(row_text(&app, middle + 3), line);

        let plain = render_request(&key(&mut app, "|"));
        rendered(&mut app, &plain, 0, plain_rows(&diff, 0), true);
        assert_eq!(app.main.offset, 100);
    }

    #[test]
    fn keeps_the_offset_when_the_rendering_cant_be_read() {
        let mut app = speaking_renderers();
        let diff = forty_hunks(&[]);
        let shown = pending_request(&app);
        rendered(&mut app, &shown, 0, plain_rows(&diff, 0), true);
        app.main.offset = 100;
        let mangled: Vec<(String, String)> = diff
            .iter()
            .map(|(text, record)| (format!("| {text}"), record.clone()))
            .collect();
        let opaque = render_request(&key(&mut app, "|"));
        rendered(&mut app, &opaque, 0, plain_rows(&mangled, 0), true);
        // Nothing in it can be matched with what was on screen, but the offset is still nearer
        // than the top.
        assert_eq!(app.main.offset, 100);
    }

    #[test]
    fn stays_on_the_line_when_rows_above_it_go() {
        let (mut app, effects) = app_with(vec![file(b" M", "file1")]);
        let diff = forty_hunks(&[]);
        rendered(
            &mut app,
            &render_request(&effects),
            0,
            plain_rows(&diff, 0),
            true,
        );
        app.main.offset = 100;
        let middle = 100 + app.page(PaneId::Main) / 2;
        let line = row_text(&app, middle);
        // The first hunk was staged elsewhere.
        let again = refresh(&mut app);
        rendered(&mut app, &again, 0, plain_rows(&forty_hunks(&[0]), 0), true);
        assert_eq!(app.main.offset, 91);
        assert_eq!(row_text(&app, middle - 9), line);
    }

    #[test]
    fn lands_on_the_nearest_line_left_when_its_own_goes() {
        let (mut app, effects) = app_with(vec![file(b" M", "file1")]);
        let diff = forty_hunks(&[]);
        rendered(
            &mut app,
            &render_request(&effects),
            0,
            plain_rows(&diff, 0),
            true,
        );
        // The middle row is hunk 10's deletion, on rows 94 to 102.
        let offset = 98 - app.page(PaneId::Main) / 2;
        app.main.offset = offset;
        assert_eq!(row_text(&app, 98).as_deref(), Some("-line105"));
        let again = refresh(&mut app);
        rendered(
            &mut app,
            &again,
            0,
            plain_rows(&forty_hunks(&[10]), 0),
            true,
        );
        // Hunk 11's header, 5 rows below, is as near as hunk 9's last row, 5 above, and below
        // wins the tie. It moved up to where hunk 10 began, and is kept on its screen row.
        assert_eq!(app.main.offset, offset - 9);
        assert_eq!(row_text(&app, 94).as_deref(), Some("@@ -112,7 +112,7 @@"));
    }

    /// Switches from a renderer stating its rows to one putting `banner` rows above them, at
    /// offset 100, giving the re-render's request, the rows it was asked for, and its rows.
    fn switch_to_banner(banner: usize) -> (App, DiffRequest, usize, Vec<Row>) {
        let mut app = speaking_renderers();
        let diff = forty_hunks(&[]);
        let shown = pending_request(&app);
        rendered(&mut app, &shown, 0, record_rows(&diff, 0), true);
        app.main.offset = 100;
        let effects = key(&mut app, "|");
        let Some(Effect::Render {
            request,
            rows_wanted,
            ..
        }) = effects
            .iter()
            .find(|effect| matches!(effect, Effect::Render { .. }))
        else {
            panic!("expected a render, got {effects:?}");
        };
        let (request, rows_wanted) = (request.clone(), *rows_wanted);
        assert_eq!(rows_wanted, 100 + 2 * app.page(PaneId::Main));
        (app, request, rows_wanted, record_rows(&diff, banner))
    }

    #[test]
    fn reads_on_until_the_line_arrives() {
        let page = speaking_renderers().page(PaneId::Main);
        // The line in the middle of the view is pushed past the rows asked for.
        let (mut app, banner, wanted, rows) = switch_to_banner(2 * page);
        assert_eq!(
            read(&mut app, &banner, &rows, 0, wanted),
            [Effect::ReadRender {
                pane: PaneId::Main,
                rows: 2 * wanted
            }]
        );
        assert_eq!(app.main.offset, 100, "still showing the previous rendering");
        assert!(app.main.pending_request().is_some());
        assert_eq!(read(&mut app, &banner, &rows, wanted, 2 * wanted), []);
        assert!(
            app.main.pending_request().is_none(),
            "shown before the render is done"
        );
        assert_eq!(app.main.offset, 100 + 2 * page);
    }

    #[test]
    fn reads_on_until_a_screenful_below_the_line_arrives() {
        let page = speaking_renderers().page(PaneId::Main);
        let (mut app, banner, wanted, rows) = switch_to_banner(page);
        let line = 100 + page / 2 + page;
        assert!(line < wanted && wanted < line + page);
        assert_eq!(
            read(&mut app, &banner, &rows, 0, wanted),
            [Effect::ReadRender {
                pane: PaneId::Main,
                rows: line + page
            }]
        );
        assert!(app.main.pending_request().is_some());
        let effects = read(&mut app, &banner, &rows, wanted, line + page);
        assert!(
            app.main.pending_request().is_none(),
            "shown before the render is done"
        );
        assert_eq!(app.main.offset, 100 + page);
        // And reads on ahead of the view, as scrolling there would.
        assert_eq!(
            effects,
            [Effect::ReadRender {
                pane: PaneId::Main,
                rows: 100 + 4 * page
            }]
        );
    }

    #[test]
    fn shows_the_staged_side_below_the_unstaged_one() {
        let (app, effects) = app_with(vec![file(b"MM", "a")]);
        assert_eq!(
            side_of(&render_into(&effects, PaneId::Main)),
            DiffSide::Unstaged
        );
        assert_eq!(
            side_of(&render_into(&effects, PaneId::Secondary)),
            DiffSide::Staged
        );
        let (Some(main), Some(secondary)) = (
            app.pane_area(PaneId::Main),
            app.pane_area(PaneId::Secondary),
        ) else {
            panic!("both panes are shown");
        };
        assert_eq!(main.bottom(), secondary.y);
        assert_eq!(secondary.bottom(), app.areas().main.bottom());
    }

    #[test]
    fn shows_a_staged_only_file_in_the_staged_pane_alone() {
        let (app, effects) = app_with(vec![file(b"M ", "a")]);
        assert_eq!(renders(&effects), [diff_request("a", DiffSide::Staged)]);
        render_into(&effects, PaneId::Secondary);
        assert_eq!(app.pane_area(PaneId::Main), None);
        assert_eq!(app.pane_area(PaneId::Secondary), Some(app.areas().main));
    }

    #[test]
    fn scrolls_the_staged_pane_shown_alone_from_the_files() {
        let (mut app, effects) = app_with(vec![file(b"M ", "a")]);
        let staged = render_into(&effects, PaneId::Secondary);
        rendered(&mut app, &staged, 0, rows(200, "staged"), true);
        key(&mut app, "<pgdown>");
        assert_eq!((app.main.offset, app.secondary.offset), (0, 2));
    }

    #[test]
    fn fits_the_staged_pane_to_its_content() {
        let (mut app, effects) = app_with(vec![file(b"MM", "a")]);
        let section = app.areas().main;
        let half = section.height / 2;
        let staged = render_into(&effects, PaneId::Secondary);
        let height = |app: &App| app.pane_area(PaneId::Secondary).map(|area| area.height);
        assert_eq!(height(&app), Some(half), "nothing shown yet");
        rendered(&mut app, &staged, 0, rows(3, "staged"), false);
        assert_eq!(height(&app), Some(half), "more may come");
        rendered(&mut app, &staged, 3, Vec::new(), true);
        assert_eq!(height(&app), Some(5), "3 rows and the frame");
        let again = render_into(
            &snapshot(&mut app, vec![file(b"MM", "a")]),
            PaneId::Secondary,
        );
        assert_eq!(height(&app), Some(5), "kept while it renders again");
        rendered(&mut app, &again, 0, rows(200, "staged"), true);
        assert_eq!(height(&app), Some(half), "too much to fit in half");
    }

    /// The heights of the unstaged and staged panes.
    fn pane_heights(app: &App) -> (Option<u16>, Option<u16>) {
        let height = |pane| app.pane_area(pane).map(|area| area.height);
        (height(PaneId::Main), height(PaneId::Secondary))
    }

    #[test]
    fn grows_the_focused_one_of_two_stacked_panes() {
        let mut app = rendered_both_sides(Config::default(), 200);
        assert_eq!(app.areas().main.height, 29);
        assert_eq!(
            pane_heights(&app),
            (Some(15), Some(14)),
            "halves while neither has focus"
        );
        key(&mut app, "0");
        assert_eq!(pane_heights(&app), (Some(19), Some(10)));
        key(&mut app, "<tab>");
        assert_eq!(pane_heights(&app), (Some(10), Some(19)));
        key(&mut app, "<esc>");
        assert_eq!(pane_heights(&app), (Some(15), Some(14)));
    }

    #[test]
    fn fits_the_staged_pane_to_its_share_of_the_height() {
        // 13 rows framed: less than its half of 14, but more than its third of 10.
        let mut app = rendered_both_sides(Config::default(), 11);
        assert_eq!(pane_heights(&app).1, Some(13));
        key(&mut app, "0");
        assert_eq!(pane_heights(&app).1, Some(10), "too much for its third");
        key(&mut app, "<tab>");
        assert_eq!(pane_heights(&app).1, Some(13), "focused, and still fitted");
    }

    #[test]
    fn keeps_halves_when_focus_doesnt_expand_a_pane() {
        let mut config = Config::default();
        config.gui.expand_focused_main_pane = false;
        let mut app = rendered_both_sides(config, 200);
        key(&mut app, "0");
        assert_eq!(pane_heights(&app), (Some(15), Some(14)));
    }

    #[test]
    fn keeps_halves_side_by_side() {
        let mut config = Config::default();
        config.gui.main_panel_split_mode = MainPanelSplitMode::Horizontal;
        let mut app = rendered_both_sides(config, 200);
        let before = (
            app.pane_area(PaneId::Main),
            app.pane_area(PaneId::Secondary),
        );
        key(&mut app, "0");
        assert_eq!(
            (
                app.pane_area(PaneId::Main),
                app.pane_area(PaneId::Secondary)
            ),
            before
        );
    }

    #[test]
    fn reads_further_into_a_pane_that_grows_with_focus() {
        let mut app = configured_app(Config::default());
        let effects = snapshot(&mut app, vec![file(b"MM", "a")]);
        let staged = render_into(&effects, PaneId::Secondary);
        key(&mut app, "0");
        let third = app.page(PaneId::Secondary);
        rendered(&mut app, &staged, 0, rows(2 * third + 1, "staged"), false);
        let effects = key(&mut app, "<tab>");
        let page = app.page(PaneId::Secondary);
        assert!(page > third);
        assert!(
            effects.contains(&Effect::ReadRender {
                pane: PaneId::Secondary,
                rows: 3 * page
            }),
            "got {effects:?}"
        );
    }

    #[test]
    fn cycles_the_screen_mode() {
        let mut app = empty_app();
        assert_eq!(app.screen_mode, ScreenMode::Normal);
        key(&mut app, "+");
        assert_eq!(app.screen_mode, ScreenMode::Half);
        key(&mut app, "+");
        assert_eq!(app.screen_mode, ScreenMode::Full);
        key(&mut app, "+");
        assert_eq!(app.screen_mode, ScreenMode::Normal);
        key(&mut app, "_");
        assert_eq!(app.screen_mode, ScreenMode::Full);
    }

    #[test]
    fn tab_switches_between_the_shown_panes() {
        let (mut app, _) = app_with(vec![file(b"MM", "a")]);
        key(&mut app, "0");
        assert_eq!((app.main_focused, app.focused_pane), (true, PaneId::Main));
        key(&mut app, "<tab>");
        assert_eq!(app.focused_pane, PaneId::Secondary);
        assert_eq!(app.focused, Panel::Files, "not the next side panel");
        key(&mut app, "<tab>");
        assert_eq!(app.focused_pane, PaneId::Main);
        key(&mut app, "<esc>");
        assert!(!app.main_focused);

        let (mut app, _) = app_with(vec![file(b"M ", "a")]);
        key(&mut app, "0");
        assert_eq!(app.focused_pane, PaneId::Secondary, "the one shown");
        key(&mut app, "<tab>");
        assert_eq!(app.focused_pane, PaneId::Secondary, "no other to go to");
    }

    #[test]
    fn enter_focuses_a_files_diff() {
        let (mut app, _) = app_with(vec![file(b" M", "a")]);
        key(&mut app, "<enter>");
        assert_eq!((app.main_focused, app.focused_pane), (true, PaneId::Main));

        let (mut app, _) = app_with(vec![file(b"M ", "a")]);
        key(&mut app, "<enter>");
        assert_eq!(
            (app.main_focused, app.focused_pane),
            (true, PaneId::Secondary),
            "the one shown"
        );
    }

    #[test]
    fn focus_follows_into_the_pane_left_with_changes() {
        let (mut app, _) = app_with(vec![file(b"MM", "a")]);
        key(&mut app, "0");
        key(&mut app, "<tab>");
        // The staged changes were committed elsewhere.
        snapshot(&mut app, vec![file(b" M", "a")]);
        assert_eq!(app.focused_pane, PaneId::Main);
        assert_eq!(app.pane_area(PaneId::Secondary), None);
    }

    #[test]
    fn focus_leaves_an_always_split_pane_left_empty() {
        let mut config = Config::default();
        config.gui.split_diff = SplitDiff::Always;
        let mut app = configured_app(config);
        snapshot(&mut app, vec![file(b"MM", "a")]);
        key(&mut app, "0");
        key(&mut app, "<tab>");
        snapshot(&mut app, vec![file(b" M", "a")]);
        assert!(app.pane_area(PaneId::Secondary).is_some(), "still shown");
        assert_eq!(app.focused_pane, PaneId::Main);
    }

    #[test]
    fn keeps_an_emptied_pane_empty() {
        let (mut app, effects) = app_with(vec![file(b"MM", "a"), file(b" M", "b")]);
        let staged = render_into(&effects, PaneId::Secondary);
        key(&mut app, "j");
        assert_eq!(
            app.selected_node().map(|node| node.path().to_string()),
            Some("a".into())
        );
        let effects = key(&mut app, "j");
        assert!(
            effects.contains(&Effect::StopRender(PaneId::Secondary)),
            "{effects:?}"
        );
        // The render of a's staged changes was on its way.
        rendered(&mut app, &staged, 0, rows(3, "staged"), true);
        assert!(app.secondary.shown.is_none());
        assert_eq!(app.pane_area(PaneId::Secondary), None);
    }

    #[test]
    fn scrolls_and_focuses_the_pane_under_the_pointer() {
        let (mut app, effects) = app_with(vec![file(b"MM", "a")]);
        let staged = render_into(&effects, PaneId::Secondary);
        rendered(&mut app, &staged, 0, rows(200, "staged"), true);
        let Some(area) = app.pane_area(PaneId::Secondary) else {
            panic!("the staged pane is shown");
        };
        let (column, row) = (area.x + 2, area.y + 2);
        mouse(&mut app, Mouse::ScrollDown, column, row);
        assert_eq!((app.main.offset, app.secondary.offset), (0, 2));
        mouse(&mut app, Mouse::Click, column, row);
        assert_eq!(
            (app.main_focused, app.focused_pane),
            (true, PaneId::Secondary)
        );
    }

    const USER_HUNK: selection::Mode = selection::Mode::Hunk {
        user_enabled: true,
        blocks: Blocks::Hunks,
    };

    const LINE: selection::Mode = selection::Mode::Line;

    #[test]
    fn selects_the_first_hunk_on_focusing_and_moves_by_hunk() {
        let mut app = diff_app(|_| {});
        key(&mut app, "0");
        // Hunk 0's deletion and addition, below the header and its context.
        assert_eq!(selected(&app, PaneId::Main), Some((8..10, HUNK)));
        key(&mut app, "j");
        assert_eq!(selected(&app, PaneId::Main), Some((17..19, HUNK)));
        key(&mut app, "<right>");
        assert_eq!(selected(&app, PaneId::Main), Some((26..28, HUNK)));
        key(&mut app, "h");
        key(&mut app, "k");
        assert_eq!(selected(&app, PaneId::Main), Some((8..10, HUNK)));
        key(&mut app, "<esc>");
        assert!(
            !app.main_focused,
            "hunk mode by default takes no escape of its own"
        );
    }

    #[test]
    fn selects_a_change_on_screen_without_scrolling() {
        let mut app = diff_app(|config| config.gui.use_hunk_mode_in_diff_view = false);
        app.main.offset = 100;
        key(&mut app, "0");
        // Hunk 11 starts on row 103; its deletion is the first change on screen.
        assert_eq!(selected(&app, PaneId::Main), Some((107..108, LINE)));
        assert_eq!(app.main.offset, 100);
        key(&mut app, "j");
        assert_eq!(selected(&app, PaneId::Main), Some((108..109, LINE)));
        key(&mut app, "<");
        assert_eq!(
            (selected(&app, PaneId::Main), app.main.offset),
            (Some((0..1, LINE)), 0)
        );
    }

    #[test]
    fn scrolls_the_focused_diff_sideways_until_it_is_left() {
        let mut app = diff_app(|config| config.gui.wrap_lines_in_diff_view = false);
        app.main.shown.as_mut().expect("a diff").diff.rows_mut()[0] =
            Row::from("+".repeat(300).as_str());
        key(&mut app, "L");
        assert_eq!(app.main.left, 0, "from a side panel");
        key(&mut app, "0");
        let third = usize::from(app.diff_area(PaneId::Main).expect("a diff").width) / 3;
        let scrolled = |app: &mut App, expected: usize| {
            key(app, "L");
            key(app, "L");
            assert_eq!(app.main.left, expected);
        };
        scrolled(&mut app, 2 * third);
        key(&mut app, "j");
        key(&mut app, "H");
        assert_eq!(app.main.left, third, "moving the selection keeps it");
        key(&mut app, "H");
        key(&mut app, "H");
        assert_eq!(app.main.left, 0);
        scrolled(&mut app, 2 * third);
        key(&mut app, "<esc>");
        assert_eq!(app.main.left, 0);
    }

    #[test]
    fn keeps_a_diff_scrolled_sideways_where_it_is_rendered_again() {
        let config = |config: &mut Config| config.gui.wrap_lines_in_diff_view = false;
        let long = "+".to_owned() + &"long ".repeat(60);
        for (text, left) in [(long.as_str(), 50), ("+short", 0)] {
            let mut app = diff_app(config);
            key(&mut app, "0");
            app.main.left = 50;
            let effects = key(&mut app, "}");
            rendered(
                &mut app,
                &render_into(&effects, PaneId::Main),
                0,
                text_rows(text),
                true,
            );
            assert_eq!(app.main.left, left);
        }
    }

    #[test]
    fn scrolls_sideways_no_further_than_a_diffs_widest_row() {
        let mut app = diff_app(|config| config.gui.wrap_lines_in_diff_view = false);
        key(&mut app, "0");
        let request = app
            .main
            .shown
            .as_ref()
            .expect("a diff")
            .diff
            .request
            .clone();
        let wider = usize::from(request.columns) + 10;
        rendered(&mut app, &request, 0, text_rows(&"+".repeat(wider)), true);
        key(&mut app, "L");
        key(&mut app, "L");
        assert_eq!(app.main.left, 10);
    }

    #[test]
    fn does_not_scroll_a_wrapped_diff_sideways() {
        let mut app = diff_app(|_| {});
        key(&mut app, "0");
        key(&mut app, "L");
        assert_eq!(app.main.left, 0);
    }

    #[test]
    fn opens_a_link_scrolled_sideways() {
        let mut app = diff_app(|config| config.gui.wrap_lines_in_diff_view = false);
        key(&mut app, "0");
        app.main.left = 10;
        let shown = app.main.shown.as_mut().expect("a diff");
        shown.diff.rows_mut()[0] = Row::from("0123456789 a link");
        shown.diff.rows_mut()[0].link(13..17, "https://example.com");
        let main = layout::inner(app.areas().main);
        let open = [Effect::OpenLink("https://example.com".into())];
        for (column, links) in [(2, false), (3, true), (6, true), (7, false)] {
            let effects = mouse(&mut app, Mouse::Click, main.x + column, main.y);
            assert_eq!(effects == open, links, "column {column}");
        }
    }

    #[test]
    fn toggles_hunk_mode_and_escapes_it_first() {
        let mut app = diff_app(|config| config.gui.use_hunk_mode_in_diff_view = false);
        key(&mut app, "0");
        key(&mut app, "a");
        assert_eq!(selected(&app, PaneId::Main), Some((8..10, USER_HUNK)));
        assert_eq!(app.escape_hint(), Some("Select line-by-line"));
        key(&mut app, "<esc>");
        assert_eq!(selected(&app, PaneId::Main), Some((8..9, LINE)));
        assert!(app.main_focused);
        assert_eq!(app.escape_hint(), Some("Exit back to side panel"));
        key(&mut app, "<esc>");
        assert!(!app.main_focused);
    }

    #[test]
    fn selects_ranges() {
        let mut app = diff_app(|config| config.gui.use_hunk_mode_in_diff_view = false);
        key(&mut app, "0");
        key(&mut app, "v");
        key(&mut app, "j");
        key(&mut app, "j");
        assert_eq!(
            selected(&app, PaneId::Main),
            Some((
                8..11,
                selection::Mode::Range {
                    sticky: true,
                    blocks: None,
                }
            ))
        );
        assert_eq!(app.escape_hint(), Some("Dismiss range select"));
        key(&mut app, "v");
        assert_eq!(selected(&app, PaneId::Main), Some((10..11, LINE)));
        key(&mut app, "<shift+up>");
        assert_eq!(
            selected(&app, PaneId::Main),
            Some((
                9..11,
                selection::Mode::Range {
                    sticky: false,
                    blocks: None,
                }
            ))
        );
        key(&mut app, "k");
        assert_eq!(
            selected(&app, PaneId::Main),
            Some((8..9, LINE)),
            "a move ends it"
        );
        key(&mut app, "<shift+down>");
        key(&mut app, "<esc>");
        assert_eq!(selected(&app, PaneId::Main), Some((9..10, LINE)));
        assert!(app.main_focused, "escape ends the range first");
    }

    #[test]
    fn selects_a_line_of_a_file_that_is_one_hunk() {
        let (mut app, effects) = app_with(vec![file(b"A ", "new")]);
        let request = render_into(&effects, PaneId::Secondary);
        let diff = [
            "diff --git a/new b/new",
            "new file mode 100644",
            "--- /dev/null",
            "+++ b/new",
            "@@ -0,0 +1,3 @@",
            "+one",
            "+two",
            "+three",
        ];
        let rows: Vec<Row> = diff.iter().map(|text| text_row(text, Vec::new())).collect();
        rendered(&mut app, &request, 0, rows, true);
        key(&mut app, "0");
        assert_eq!(app.focused_pane, PaneId::Secondary);
        assert_eq!(selected(&app, PaneId::Secondary), Some((5..6, LINE)));
        key(&mut app, "a");
        assert_eq!(selected(&app, PaneId::Secondary), Some((5..8, USER_HUNK)));
    }

    #[test]
    fn selects_nothing_in_a_diff_without_changes() {
        let (mut app, effects) = app_with(vec![file(b"R ", "new")]);
        let request = render_into(&effects, PaneId::Secondary);
        let diff = [
            "diff --git a/old b/new",
            "similarity index 100%",
            "rename from old",
            "rename to new",
        ];
        let rows: Vec<Row> = diff.iter().map(|text| text_row(text, Vec::new())).collect();
        rendered(&mut app, &request, 0, rows, true);
        key(&mut app, "0");
        assert_eq!(selected(&app, PaneId::Secondary), None);
    }

    #[test]
    fn scrolls_a_diff_with_nothing_to_select() {
        let rows = |count: usize| -> Vec<Row> {
            let texts = (0..count).map(|row| format!("row {row}"));
            texts.map(|text| text_row(&text, Vec::new())).collect()
        };
        let mut app = focused_on(rows(100), false);
        let page = app.page(PaneId::Main);
        let offset_after = |app: &mut App, name: &str| {
            key(app, name);
            app.main.offset
        };
        assert_eq!(offset_after(&mut app, "."), page - 1);
        assert_eq!(offset_after(&mut app, ","), 0);
        key(&mut app, ">");
        let request = app
            .main
            .shown
            .as_ref()
            .expect("a diff")
            .diff
            .request
            .clone();
        rendered(&mut app, &request, 100, rows(200), true);
        assert_eq!(app.main.offset, 300 - page);
        assert_eq!(offset_after(&mut app, "<"), 0);
        assert_eq!(offset_after(&mut app, ">"), 300 - page);
        assert_eq!(offset_after(&mut app, "."), 300 - page, "no further");

        let mut app = focused_on(rows(5), true);
        assert_eq!(offset_after(&mut app, "."), 0, "it all fits");
    }

    #[test]
    fn goes_to_the_end_of_a_diff_rendered_again_as_it_was_read() {
        let mut app = focused_on(wrapped_rows(&added_prose(100, 0), 40), false);
        key(&mut app, ">");
        let effects = key(&mut app, "}");
        let effects = app.update(Message::Rendered {
            pane: PaneId::Main,
            request: render_into(&effects, PaneId::Main),
            update: Ok(Update {
                from: 0,
                rows: wrapped_rows(&added_prose(100, 0), 40),
                images: Vec::new(),
                done: false,
            }),
        });
        assert!(
            effects.contains(&Effect::ReadRender {
                pane: PaneId::Main,
                rows: usize::MAX
            }),
            "{effects:?}"
        );
    }

    #[test]
    fn scrolling_gives_up_going_to_the_end_of_a_diff_still_read() {
        let rows = |count: usize| -> Vec<Row> { (0..count).map(|_| Row::from("row")).collect() };
        for scroll in ["k", "K", "wheel"] {
            let mut app = focused_on(rows(100), false);
            key(&mut app, ">");
            if scroll == "wheel" {
                let main = app.areas().main;
                mouse(&mut app, Mouse::ScrollUp, main.x + 1, main.y + 1);
            } else {
                key(&mut app, scroll);
            }
            let offset = app.main.offset;
            let request = app
                .main
                .shown
                .as_ref()
                .expect("a diff")
                .diff
                .request
                .clone();
            rendered(&mut app, &request, 100, rows(200), true);
            assert_eq!(app.main.offset, offset, "{scroll}");
        }
    }

    #[test]
    fn carries_hunk_mode_the_user_chose_into_the_other_pane() {
        let mut config = Config::default();
        config.gui.use_hunk_mode_in_diff_view = false;
        let mut app = configured_app(config);
        let effects = snapshot(&mut app, vec![file(b"MM", "file1")]);
        let diff = plain_rows(&forty_hunks(&[]), 0);
        for pane in PaneId::ALL {
            rendered(
                &mut app,
                &render_into(&effects, pane),
                0,
                diff.clone(),
                true,
            );
        }
        key(&mut app, "0");
        key(&mut app, "<tab>");
        assert_eq!(
            selected(&app, PaneId::Secondary).map(|(_, mode)| mode),
            Some(LINE)
        );
        key(&mut app, "a");
        key(&mut app, "<tab>");
        assert_eq!(
            selected(&app, PaneId::Main).map(|(_, mode)| mode),
            Some(USER_HUNK)
        );
    }

    #[test]
    fn clicks_and_drags_select() {
        let mut app = diff_app(|_| {});
        let Some(area) = app.pane_area(PaneId::Main) else {
            panic!("the main pane is shown");
        };
        let inner = layout::inner(area);
        let at = |row: u16| (inner.x + 1, inner.y + row);
        let (column, row) = at(18);
        mouse(&mut app, Mouse::Click, column, row);
        assert!(app.main_focused);
        assert_eq!(
            selected(&app, PaneId::Main),
            Some((17..19, HUNK)),
            "its hunk"
        );
        mouse(&mut app, Mouse::Click, column, row);
        assert_eq!(
            selected(&app, PaneId::Main),
            Some((18..19, LINE)),
            "within it, the row"
        );
        let (column, row) = at(21);
        mouse(&mut app, Mouse::Drag, column, row);
        assert_eq!(
            selected(&app, PaneId::Main),
            Some((
                18..22,
                selection::Mode::Range {
                    sticky: false,
                    blocks: None,
                }
            ))
        );
    }

    #[test]
    fn scrolls_while_dragging_a_range_past_a_panes_edge() {
        let mut app = diff_app(|_| {});
        let Some(area) = app.pane_area(PaneId::Main) else {
            panic!("the main pane is shown");
        };
        let inner = layout::inner(area);
        let page = app.page(PaneId::Main);
        mouse(&mut app, Mouse::Click, inner.x + 1, inner.y + 6);
        let effects = mouse(&mut app, Mouse::Drag, inner.x + 1, inner.bottom());
        let Some(&Effect::Autoscroll(tick)) = effects.first() else {
            panic!("expected scrolling to be scheduled, got {effects:?}");
        };
        assert_eq!(
            selected(&app, PaneId::Main).map(|(rows, _)| rows),
            Some(6..page),
            "to the last row in view"
        );
        let next = app.update(Message::Autoscroll(tick.generation));
        assert_eq!(app.main.offset, 1);
        assert_eq!(
            selected(&app, PaneId::Main).map(|(rows, _)| rows),
            Some(6..page + 1),
            "anchored where the drag started"
        );
        let Some(&Effect::Autoscroll(next)) = next.first() else {
            panic!("expected it to carry on, got {next:?}");
        };
        mouse(&mut app, Mouse::Release, inner.x + 1, inner.bottom());
        assert_eq!(app.update(Message::Autoscroll(next.generation)), []);
        assert_eq!(app.main.offset, 1, "released, it stops");
    }

    #[test]
    fn goes_to_the_bottom_once_the_rest_is_read() {
        let (mut app, effects) = app_with(vec![file(b" M", "file1")]);
        let request = render_into(&effects, PaneId::Main);
        let rows = plain_rows(&forty_hunks(&[]), 0);
        rendered(&mut app, &request, 0, rows[..100].to_vec(), false);
        // Focusing renders it again, as the renderer may change.
        let request = render_into(&key(&mut app, "0"), PaneId::Main);
        rendered(&mut app, &request, 0, rows[..100].to_vec(), false);
        let effects = key(&mut app, ">");
        assert!(effects.contains(&Effect::ReadRender {
            pane: PaneId::Main,
            rows: usize::MAX
        }));
        rendered(&mut app, &request, 100, rows[100..].to_vec(), true);
        let last = rows.len() - 1;
        assert_eq!(selected(&app, PaneId::Main), Some((last..last + 1, LINE)));
        assert!(app.main.offset + app.page(PaneId::Main) > last, "in view");
    }

    /// The main pane focused on `diff` when only its first 100 rows are read.
    fn focused_when_partly_read(diff: &[Row]) -> (App, DiffRequest, Vec<Effect>) {
        let (mut app, effects) = app_with(vec![file(b" M", "file1")]);
        let request = render_into(&effects, PaneId::Main);
        rendered(&mut app, &request, 0, diff[..100].to_vec(), false);
        let request = render_into(&key(&mut app, "0"), PaneId::Main);
        let effects = app.update(Message::Rendered {
            pane: PaneId::Main,
            request: request.clone(),
            update: Ok(Update {
                from: 0,
                rows: diff[..100].to_vec(),
                images: Vec::new(),
                done: false,
            }),
        });
        (app, request, effects)
    }

    /// A diff of `file1` under the hunk header `hunk`, adding 300 lines, with `after` below them.
    fn long_hunk(hunk: &str, after: &str) -> Vec<Row> {
        let mut diff = String::from("diff --git a/file1 b/file1\n--- a/file1\n+++ b/file1\n");
        diff.push_str(hunk);
        diff.push_str(&"+line\n".repeat(300));
        diff.push_str(after);
        text_rows(&diff)
    }

    #[test]
    fn selects_the_rest_of_a_hunk_once_it_is_read() {
        let diff = long_hunk("@@ -1 +1,301 @@\n", " after\n");
        let (mut app, request, effects) = focused_when_partly_read(&diff);
        assert_eq!(selected(&app, PaneId::Main), Some((4..100, HUNK)));
        assert!(
            effects.contains(&Effect::ReadRender {
                pane: PaneId::Main,
                rows: 200
            }),
            "reads on to its end: {effects:?}"
        );
        key(&mut app, "<space>");
        assert_eq!(
            app.notice.take().as_deref(),
            Some("The selected lines are still being read"),
            "rather than staging a part"
        );
        rendered(&mut app, &request, 100, diff[100..200].to_vec(), false);
        assert_eq!(selected(&app, PaneId::Main), Some((4..200, HUNK)));
        rendered(&mut app, &request, 200, diff[200..].to_vec(), true);
        assert_eq!(selected(&app, PaneId::Main), Some((4..304, HUNK)));
        assert!(!key(&mut app, "<space>").is_empty());
        assert_eq!(app.notice, None);
    }

    #[test]
    fn selects_a_line_once_a_long_hunk_is_the_whole_file() {
        let diff = long_hunk("@@ -0,0 +1,300 @@\n", "");
        let (mut app, request, _) = focused_when_partly_read(&diff);
        rendered(&mut app, &request, 100, diff[100..].to_vec(), true);
        assert_eq!(selected(&app, PaneId::Main), Some((4..5, LINE)));
    }

    #[test]
    fn reads_through_a_hunk_taller_than_the_pane_before_leaving_it() {
        let (mut app, effects) = app_with(vec![file(b" M", "file1")]);
        let mut diff = String::from("diff --git a/file1 b/file1\n--- a/file1\n+++ b/file1\n");
        for start in [1, 102, 203] {
            diff.push_str(&format!("@@ -{start} +{start},101 @@\n"));
            diff.push_str(&"+line\n".repeat(100));
            diff.push_str(" after\n");
        }
        let diff = text_rows(&diff);
        let request = render_into(&effects, PaneId::Main);
        rendered(&mut app, &request, 0, diff.clone(), true);
        let request = render_into(&key(&mut app, "0"), PaneId::Main);
        rendered(&mut app, &request, 0, diff, true);
        let page = app.page(PaneId::Main);
        let (first, second) = (4..104, 106..206);
        assert_eq!(selected(&app, PaneId::Main), Some((first.clone(), HUNK)));

        let mut presses = 0;
        while app.main.offset + page < first.end {
            let before = app.main.offset;
            key(&mut app, "j");
            assert_eq!(selected(&app, PaneId::Main), Some((first.clone(), HUNK)));
            assert!((before + 1..=before + page / 2).contains(&app.main.offset));
            presses += 1;
        }
        assert!(presses > 1);
        assert_eq!(app.main.offset + page, first.end, "no further than its end");
        key(&mut app, "j");
        assert_eq!(selected(&app, PaneId::Main), Some((second.clone(), HUNK)));
        assert_eq!(app.main.offset, second.start, "from its start");

        key(&mut app, "k");
        assert_eq!(selected(&app, PaneId::Main), Some((first.clone(), HUNK)));
        assert_eq!(app.main.offset + page, first.end, "from its end");
        for _ in 0..presses {
            key(&mut app, "k");
        }
        assert_eq!(app.main.offset, first.start);

        key(&mut app, "l");
        assert_eq!(
            selected(&app, PaneId::Main),
            Some((second, HUNK)),
            "going by hunk leaves it at once"
        );
        app.main.offset = 0;
        key(&mut app, "j");
        assert_eq!(
            selected(&app, PaneId::Main),
            Some((208..308, HUNK)),
            "with nothing of it in view, there is nothing to read on from"
        );
    }

    #[test]
    fn stays_at_the_end_of_a_tall_hunk_with_none_after_it() {
        let (mut app, effects) = app_with(vec![file(b" M", "file1")]);
        let mut diff = String::from("diff --git a/file1 b/file1\n--- a/file1\n+++ b/file1\n");
        diff.push_str("@@ -1 +1,101 @@\n");
        diff.push_str(&"+line\n".repeat(100));
        diff.push_str(" after\n");
        let diff = text_rows(&diff);
        let request = render_into(&effects, PaneId::Main);
        rendered(&mut app, &request, 0, diff.clone(), true);
        let request = render_into(&key(&mut app, "0"), PaneId::Main);
        rendered(&mut app, &request, 0, diff, true);
        let page = app.page(PaneId::Main);
        let hunk = 4..104;

        app.main.offset = hunk.end - page;
        key(&mut app, "j");
        assert_eq!(app.main.offset, hunk.end - page, "at its end");
        app.main.offset = hunk.end - 1;
        key(&mut app, "j");
        assert_eq!(app.main.offset, hunk.end - 1, "scrolled past its end");
        app.main.offset = 0;
        key(&mut app, "k");
        assert_eq!(app.main.offset, 0, "with the header above it in view");
        app.main.offset = hunk.end;
        key(&mut app, "j");
        assert_eq!(app.main.offset, hunk.start, "back to it from out of view");
        assert_eq!(selected(&app, PaneId::Main), Some((hunk, HUNK)));
    }

    /// `speaking_renderers` showing `forty_hunks` with the main pane focused.
    fn focused_renderers(configure: impl FnOnce(&mut App)) -> App {
        let mut app = speaking_renderers();
        configure(&mut app);
        let diff = forty_hunks(&[]);
        let shown = pending_request(&app);
        rendered(&mut app, &shown, 0, plain_rows(&diff, 0), true);
        let again = render_into(&key(&mut app, "0"), PaneId::Main);
        rendered(&mut app, &again, 0, plain_rows(&diff, 0), true);
        app
    }

    /// Switches to the renderer putting 3 rows above the diff.
    fn show_banner(app: &mut App) {
        let banner = render_into(&key(app, "|"), PaneId::Main);
        rendered(app, &banner, 0, plain_rows(&forty_hunks(&[]), 3), true);
    }

    #[test]
    fn keeps_the_selection_on_its_lines_when_switching_renderers() {
        let mut app = focused_renderers(|_| {});
        for _ in 0..3 {
            key(&mut app, "l");
        }
        assert_eq!(selected(&app, PaneId::Main), Some((35..37, HUNK)));
        let offset = app.main.offset;
        show_banner(&mut app);
        assert_eq!(selected(&app, PaneId::Main), Some((38..40, HUNK)));
        assert_eq!(app.main.offset, offset + 3);
    }

    #[test]
    fn keeps_the_selection_on_a_span_s_line_when_switching_renderers() {
        let id = "file1::fn::f";
        let header = format!("1;s;;{id};file1");
        let unit = format!("1;s;1;{id};file1");
        let spans = || {
            rows_with_records(&[
                ("FILE file1", &["1;f;;;file1"]),
                ("ENTITY f", &[&header, "1;e;3-3;3-3;file1"]),
                ("  fn f() {", &[&header, "1;c;2;2;file1"]),
                ("~ THREE", &[&unit, "1;e;3-3;3-3;file1"]),
                ("  }", &[&header, "1;c;4;4;file1"]),
            ])
        };
        let lines = || {
            rows_with_records(&[
                ("FILE file1", &["1;f;;;file1"]),
                (" fn f() {", &["1;c;2;2;file1"]),
                ("-three", &["1;d;3;3;file1"]),
                ("+THREE", &["1;a;3;;file1"]),
                (" }", &["1;c;4;4;file1"]),
            ])
        };
        let mut app = speaking_renderers();
        let shown = pending_request(&app);
        rendered(&mut app, &shown, 0, spans(), true);
        let again = render_into(&key(&mut app, "0"), PaneId::Main);
        rendered(&mut app, &again, 0, spans(), true);
        app.main.selection = Some(Selection::line(3));
        let cursor = |app: &App| app.main.selection.map(|selection| selection.cursor);

        let other = render_into(&key(&mut app, "|"), PaneId::Main);
        rendered(&mut app, &other, 0, lines(), true);
        assert_eq!(cursor(&app), Some(3), "on the line the span stands for");

        let back = render_into(&key(&mut app, "|"), PaneId::Main);
        rendered(&mut app, &back, 0, spans(), true);
        assert_eq!(cursor(&app), Some(3), "on the unit rather than the header");
    }

    #[test]
    fn keeps_a_selection_off_screen_on_its_line_without_following_it() {
        let mut app = focused_renderers(|_| {});
        key(&mut app, "a");
        assert_eq!(selected(&app, PaneId::Main), Some((8..9, LINE)));
        app.main.offset = 100;
        show_banner(&mut app);
        assert_eq!(app.main.offset, 103, "the middle row kept its place");
        assert_eq!(selected(&app, PaneId::Main), Some((11..12, LINE)));
    }

    #[test]
    fn keeps_the_view_by_the_end_of_a_range_on_screen() {
        let mut app = focused_renderers(|_| {});
        key(&mut app, "a");
        key(&mut app, "v");
        for _ in 0..12 {
            key(&mut app, "l");
        }
        let sticky = selection::Mode::Range {
            sticky: true,
            blocks: None,
        };
        assert_eq!(selected(&app, PaneId::Main), Some((8..117, sticky)));
        // The cursor, at the range's lower end, is off screen and its upper end on it.
        app.main.offset = 0;
        show_banner(&mut app);
        assert_eq!(app.main.offset, 3, "by the upper end");
        assert_eq!(selected(&app, PaneId::Main), Some((11..120, sticky)));
    }

    #[test]
    fn a_range_whose_far_end_goes_becomes_a_line() {
        let (mut app, effects) = app_with(vec![file(b" M", "file1")]);
        let request = render_into(&effects, PaneId::Main);
        rendered(
            &mut app,
            &request,
            0,
            plain_rows(&forty_hunks(&[]), 0),
            true,
        );
        let request = render_into(&key(&mut app, "0"), PaneId::Main);
        rendered(
            &mut app,
            &request,
            0,
            plain_rows(&forty_hunks(&[]), 0),
            true,
        );
        key(&mut app, "a");
        key(&mut app, "v");
        key(&mut app, "l");
        key(&mut app, "j");
        assert_eq!(
            selected(&app, PaneId::Main),
            Some((
                8..19,
                selection::Mode::Range {
                    sticky: true,
                    blocks: None,
                }
            ))
        );
        // Hunk 0, where the range began, was staged elsewhere.
        let again = refresh(&mut app);
        rendered(&mut app, &again, 0, plain_rows(&forty_hunks(&[0]), 0), true);
        assert_eq!(selected(&app, PaneId::Main), Some((9..10, LINE)));
    }

    #[test]
    fn keeps_the_staged_panes_selection_too() {
        let (mut app, effects) = app_with(vec![file(b"MM", "file1")]);
        for pane in PaneId::ALL {
            let diff = plain_rows(&forty_hunks(&[]), 0);
            rendered(&mut app, &render_into(&effects, pane), 0, diff, true);
        }
        let effects = key(&mut app, "0");
        for pane in PaneId::ALL {
            let diff = plain_rows(&forty_hunks(&[]), 0);
            rendered(&mut app, &render_into(&effects, pane), 0, diff, true);
        }
        key(&mut app, "<tab>");
        key(&mut app, "j");
        assert_eq!(selected(&app, PaneId::Secondary), Some((17..19, HUNK)));
        let effects = snapshot(&mut app, vec![file(b"MM", "file1")]);
        let staged = render_into(&effects, PaneId::Secondary);
        rendered(
            &mut app,
            &staged,
            0,
            plain_rows(&forty_hunks(&[0]), 0),
            true,
        );
        assert_eq!(selected(&app, PaneId::Secondary), Some((8..10, HUNK)));
    }

    /// Staging the change the focused pane has selected, then showing the diffs it leaves.
    fn stage_and_render(app: &mut App, files: Vec<File>, diffs: &[(PaneId, &str)]) -> Vec<Effect> {
        let effects = key(app, "<space>");
        assert_eq!(app.update(Message::Core(Event::Staged(Ok(Vec::new())))), []);
        let renders = snapshot(app, files);
        for (pane, diff) in diffs {
            rendered(app, &render_into(&renders, *pane), 0, text_rows(diff), true);
        }
        effects
    }

    const TWO_FILES: &str = "\
diff --git a/file1 b/file1
--- a/file1
+++ b/file1
@@ -1,10 +1,10 @@
 one
 two
-three
+THREE
 four
 five
 six
 seven
 eight
-nine
+NINE
 ten
diff --git a/file2 b/file2
--- a/file2
+++ b/file2
@@ -1,3 +1,3 @@
 one
 two
-three
+THREE
";

    #[test]
    fn a_wrapped_line_is_selected_and_staged_as_one() {
        let mut app = focused_on(wrapped_rows(&added_prose(3, 10), 20), true);
        let inner = layout::inner(app.pane_area(PaneId::Main).expect("the main pane"));
        assert_eq!(selected(&app, PaneId::Main), Some((5..6, LINE)), "+000");
        // The file's header is on two rows, and each added line on three.
        mouse(&mut app, Mouse::Click, inner.x + 1, inner.y + 10);
        assert_eq!(selected(&app, PaneId::Main), Some((6..7, LINE)), "+001");
        mouse(&mut app, Mouse::Drag, inner.x + 1, inner.y + 13);
        assert_eq!(
            selected(&app, PaneId::Main).map(|(rows, _)| rows),
            Some(6..8),
            "to +002"
        );
        mouse(&mut app, Mouse::Click, inner.x + 1, inner.y + 9);
        key(&mut app, "j");
        assert_eq!(selected(&app, PaneId::Main), Some((7..8, LINE)), "+002");
        let effects = key(&mut app, "<space>");
        let [Effect::Core(Command::Change(Change::Stage(files)))] = &effects[..] else {
            panic!("expected to stage, got {effects:?}");
        };
        assert_eq!(
            files[0].lines,
            [ChangeLine {
                line: 4,
                deleted: false
            }]
        );
    }

    #[test]
    fn pages_by_the_rows_wrapped_lines_take() {
        let mut app = focused_on(wrapped_rows(&added_prose(60, 10), 20), true);
        let page = app.page(PaneId::Main);
        key(&mut app, ".");
        let down = 5 + page / 3;
        assert_eq!(
            selected(&app, PaneId::Main).map(|(rows, _)| rows),
            Some(down..down + 1)
        );
        assert_eq!(
            app.main.offset + page,
            6 + 3 * (down + 1 - 5),
            "all three rows of it at the bottom"
        );
        key(&mut app, ",");
        assert_eq!(selected(&app, PaneId::Main), Some((5..6, LINE)));
        key(&mut app, ">");
        assert_eq!(app.main.offset, 6 + 3 * 60 - page);
        let main = app.areas().main;
        mouse(&mut app, Mouse::ScrollUp, main.x + 2, main.y + 2);
        assert_eq!(app.main.offset, 6 + 3 * 60 - page - 2, "into a line");
    }

    #[test]
    fn steps_with_lines_beyond_the_selection_in_view() {
        let offsets = |app: &mut App, label: &str, count: usize| -> Vec<usize> {
            (0..count)
                .map(|_| {
                    key(app, label);
                    app.main.offset
                })
                .collect()
        };
        let mut app = focused_on(wrapped_rows(&added_prose(60, 0), 40), true);
        let page = app.page(PaneId::Main);
        for _ in 0..page - 8 {
            key(&mut app, "j");
        }
        assert_eq!(app.main.selection.map(|at| at.cursor), Some(page - 3));
        assert_eq!(app.main.offset, 0);
        assert_eq!(offsets(&mut app, "j", 2), [1, 2]);
        assert_eq!(offsets(&mut app, "<s-down>", 2), [3, 4]);
        let bottom = 65 - page;
        assert_eq!(*offsets(&mut app, "j", 60).last().expect("steps"), bottom);
        let up = offsets(&mut app, "k", page - 1);
        assert_eq!(up[page - 4..], [bottom, bottom - 1, bottom - 2]);

        app.config.gui.scroll_off_behavior = poorgit_config::ScrollOffBehavior::Jump;
        key(&mut app, "<");
        assert_eq!(app.main.offset, 0);
        let down = offsets(&mut app, "j", page);
        assert_eq!(down[page - 2..], [0, page - page / 2]);

        let mut app = focused_on(wrapped_rows(&added_prose(page, 0), 40), true);
        app.config.gui.scroll_off_behavior = poorgit_config::ScrollOffBehavior::Jump;
        let down = offsets(&mut app, "j", page);
        assert_eq!(down.last(), Some(&5), "as far as the diff's end");
    }

    #[test]
    fn steps_blocks_with_scroll_off() {
        let unit_rows = |count: usize| -> Vec<Row> {
            let mut rows = Vec::new();
            for unit in 1..=count {
                let line = u32::try_from(unit * 2).expect("line fits u32");
                let records = [
                    format!("1;s;{unit};file1::fn::f;file1"),
                    format!("1;a;{line};;file1"),
                ]
                .into_iter()
                .filter_map(|payload| osc1717e::parse(&payload))
                .collect();
                rows.push(text_row(&format!("u{unit}"), records));
                rows.push(text_row(
                    "context",
                    osc1717e::parse(&format!("1;c;{};{};file1", line + 1, line + 1))
                        .into_iter()
                        .collect(),
                ));
            }
            rows
        };

        let mut app = focused_on(unit_rows(30), true);
        let page = app.page(PaneId::Main);
        app.config.gui.scroll_off_margin = 3;
        // Step down until the selected unit is within 3 rows of the bottom.
        while app.main.selection.expect("a selection").rows().end + 3 <= page {
            key(&mut app, "j");
        }
        assert!(
            app.main.offset > 0,
            "stepping down in unit mode scrolls early to keep scrollOffMargin below"
        );
        let selected = app.main.selection.expect("a selection").rows();
        assert_eq!(
            app.main.offset + page - selected.end,
            3,
            "leaves scrollOffMargin rows below the selected unit"
        );

        // PrevHunk / NextHunk (`<left>` / `<right>`) honour scrollOffMargin too.
        let before_offset = app.main.offset;
        key(&mut app, "<right>");
        assert!(app.main.offset > before_offset);
        assert_eq!(
            app.main.offset + page - app.main.selection.expect("a selection").rows().end,
            3
        );

        // Step further down so there is room above to test upward scrollOffMargin.
        for _ in 0..5 {
            key(&mut app, "j");
        }
        while app.main.selection.expect("a selection").rows().start > app.main.offset + 3 {
            key(&mut app, "k");
        }
        key(&mut app, "k");
        assert_eq!(
            app.main.selection.expect("a selection").rows().start - app.main.offset,
            3,
            "leaves scrollOffMargin rows above the selected unit"
        );
        let before_offset = app.main.offset;
        key(&mut app, "<left>");
        assert!(app.main.offset < before_offset);
        assert_eq!(
            app.main.selection.expect("a selection").rows().start - app.main.offset,
            3
        );

        // Extending by block (`<s-up>`) keeps scrollOffMargin above the moving end.
        let before_offset = app.main.offset;
        key(&mut app, "<s-up>");
        assert!(app.main.offset < before_offset);
        assert_eq!(
            app.main.selection.expect("a selection").rows().start - app.main.offset,
            3
        );
    }

    #[test]
    fn keeps_the_moving_end_of_a_range_on_screen() {
        for (start, extend) in [("v", ["j", "k"]), ("", ["<s-down>", "<s-up>"])] {
            let mut app = focused_on(wrapped_rows(&added_prose(60, 10), 20), true);
            if !start.is_empty() {
                key(&mut app, start);
            }
            let page = app.page(PaneId::Main);
            for down in [true, false] {
                for _ in 0..40 {
                    key(&mut app, extend[usize::from(!down)]);
                    let cursor = app.main.selection.expect("a selection").cursor;
                    let row = app
                        .main
                        .shown
                        .as_ref()
                        .expect("a rendering")
                        .screen_rows(cursor..cursor + 1);
                    let offset = app.main.offset;
                    assert!(
                        offset <= row.start && row.end <= offset + page,
                        "{row:?} from {offset}"
                    );
                }
            }
        }
    }

    #[test]
    fn pages_through_lines_taller_than_the_pane() {
        let lines = [10, 10, 10, 1000, 10, 10, 10, 1000, 10, 10];
        let diff: String = lines
            .map(|words| format!("+{}\n", "word ".repeat(words)))
            .concat();
        let text = added_prose(0, 0).replace("+1,1 ", "+1,11 ") + &diff;
        let mut app = focused_on(wrapped_rows(&text, 20), true);
        let page = app.page(PaneId::Main);
        let height = app.main.shown.as_ref().map_or(0, |shown| shown.height());
        let mut seen = Vec::new();
        for (page_key, down) in [(".", true), (",", false)] {
            seen.clear();
            for _ in 0..height {
                let before = app.main.offset;
                key(&mut app, page_key);
                let (from, to) = if down {
                    (before, app.main.offset)
                } else {
                    (app.main.offset, before)
                };
                assert!(to >= from && to - from <= page, "{page_key} {from} {to}");
                seen.push(to - from);
            }
            assert!(
                seen.iter().filter(|&&paged| paged > 0).count() < 2 * height / page + 10,
                "by pages rather than rows"
            );
            let end = if down { height - page } else { 4 };
            assert!(
                app.main.offset.abs_diff(end) <= 4,
                "{page_key} to {} of {height}: {seen:?}",
                app.main.offset
            );
        }
    }

    #[test]
    fn reads_on_by_the_rows_wrapped_lines_take() {
        let (mut app, effects) = app_with(vec![file(b" M", "file1")]);
        let request = render_into(&effects, PaneId::Main);
        let rows = wrapped_rows(&added_prose(60, 10), 20);
        let page = app.page(PaneId::Main);
        let filling = |pages: usize| 5 + (pages * page - 6).div_ceil(3);
        let mut read = |from: usize, to: usize| {
            app.update(Message::Rendered {
                pane: PaneId::Main,
                request: request.clone(),
                update: Ok(Update {
                    from,
                    rows: rows[from..to].to_vec(),
                    images: Vec::new(),
                    done: false,
                }),
            })
        };
        assert_eq!(
            read(0, filling(1)),
            [Effect::ReadRender {
                pane: PaneId::Main,
                rows: 3 * page
            }],
            "shown once it fills the view"
        );
        assert_eq!(read(filling(1), filling(2)), []);
    }

    #[test]
    fn keeps_a_wrapped_line_on_its_screen_row_at_another_width() {
        let diff = added_prose(60, 10);
        let mut app = focused_on(wrapped_rows(&diff, 20), true);
        for _ in 0..20 {
            key(&mut app, "j");
        }
        let top = |app: &App| {
            let shown = app.main.shown.as_ref().expect("a rendering");
            shown.top(25) - app.main.offset
        };
        let on_screen = top(&app);
        let effects = app.update(Message::Resize {
            width: 150,
            height: 40,
        });
        let request = render_into(&effects, PaneId::Main);
        rendered(&mut app, &request, 0, wrapped_rows(&diff, 30), true);
        assert_eq!(selected(&app, PaneId::Main), Some((25..26, LINE)));
        assert_eq!(top(&app), on_screen);
    }

    #[test]
    fn paging_through_a_tall_line_gives_up_on_the_next_hunk() {
        let rows = wrapped_rows(&added_prose(1, 1000), 20);
        let mut app = focused_on(rows.clone(), false);
        let request = app
            .main
            .shown
            .as_ref()
            .expect("a rendering")
            .diff
            .request
            .clone();
        let tall = selected(&app, PaneId::Main);
        assert_eq!(tall, Some((5..6, LINE)));
        key(&mut app, "l");
        key(&mut app, ".");
        let offset = app.main.offset;
        let more = [rows, text_rows(FILE1_DIFF)].concat();
        rendered(&mut app, &request, 0, more, true);
        assert_eq!(
            (selected(&app, PaneId::Main), app.main.offset),
            (tall, offset)
        );
    }

    #[test]
    fn keeps_the_top_row_of_a_log_at_another_width() {
        let mut app = app_with_branches();
        let request = pending_request(&app);
        assert!(matches!(request.source, Source::Log { .. }));
        let log: String = (0..200)
            .map(|line| format!("{line:03}{}\n", " word".repeat(12)))
            .collect();
        rendered(&mut app, &request, 0, wrapped_rows(&log, 80), true);
        app.main.offset = 100;
        let mut top = |width, columns| {
            let effects = app.update(Message::Resize { width, height: 40 });
            let request = render_into(&effects, PaneId::Main);
            let rows = wrapped_rows(&log, columns);
            // As much of it as is asked for, until it is shown.
            let mut read = 0;
            while app.main.pending_request().is_some() {
                assert!(read < rows.len(), "never shown");
                let to = (read + 20).min(rows.len());
                rendered(
                    &mut app,
                    &request,
                    read,
                    rows[read..to].to_vec(),
                    to == rows.len(),
                );
                read = to;
            }
            (app.main.offset, app.main.row_at(0))
        };
        assert_eq!(top(100, 20), (400, Some(100)), "on four rows each");
        assert_eq!(top(120, 80), (100, Some(100)));
    }

    #[test]
    fn fills_the_pane_below_a_line_partly_scrolled_off() {
        let diff = added_prose(200, 12).replace("+030", &format!("+030{}", " word".repeat(90)));
        let mut app = focused_on(wrapped_rows(&diff, 80), true);
        app.main.selection = Some(Selection {
            cursor: 35,
            anchor: 35,
            mode: selection::Mode::Line,
        });
        app.main.offset = 35 + 5;
        let request = refresh(&mut app);
        for (from, row) in wrapped_rows(&diff, 40).into_iter().enumerate() {
            rendered(&mut app, &request, from, vec![row], false);
            if app.main.pending_request().is_none() {
                break;
            }
        }
        let shown = app.main.shown.as_ref().expect("a rendering");
        assert_eq!(app.main.offset, shown.top(35) + 5);
        let page = app.page(PaneId::Main);
        assert!(
            shown.height() >= app.main.offset + page,
            "{}",
            shown.height()
        );
    }

    #[test]
    fn stays_within_a_line_taller_than_the_pane() {
        let (mut app, effects) = app_with(vec![file(b" M", "file1")]);
        let diff = added_prose(1, 1000);
        let request = render_into(&effects, PaneId::Main);
        rendered(&mut app, &request, 0, wrapped_rows(&diff, 20), true);
        app.main.offset = 100;
        let again = refresh(&mut app);
        rendered(&mut app, &again, 0, wrapped_rows(&diff, 20), true);
        assert_eq!(app.main.offset, 100);
        let wider = refresh(&mut app);
        rendered(&mut app, &wider, 0, wrapped_rows(&diff, 80), true);
        let last = app.main.shown.as_ref().map(|shown| shown.height() - 1);
        assert_eq!(Some(app.main.offset), last, "as far as it goes");
    }

    #[test]
    fn goes_from_hunk_to_hunk_and_file_to_file() {
        let mut app = focused_on(text_rows(TWO_FILES), true);
        assert_eq!(selected(&app, PaneId::Main), Some((6..7, LINE)), "-three");
        key(&mut app, "l");
        assert_eq!(selected(&app, PaneId::Main), Some((13..14, LINE)), "-nine");
        key(&mut app, "h");
        assert_eq!(selected(&app, PaneId::Main), Some((6..7, LINE)));
        key(&mut app, "n");
        assert_eq!(
            selected(&app, PaneId::Main),
            Some((16..17, LINE)),
            "file2's header"
        );
        key(&mut app, "n");
        assert_eq!(
            selected(&app, PaneId::Main),
            Some((16..17, LINE)),
            "no file after it"
        );
        key(&mut app, "N");
        assert_eq!(
            selected(&app, PaneId::Main),
            Some((0..1, LINE)),
            "file1's header"
        );
        key(&mut app, "l");
        key(&mut app, "<shift+down>");
        assert_eq!(
            selected(&app, PaneId::Main).map(|(rows, _)| rows),
            Some(6..8)
        );
        key(&mut app, "l");
        assert_eq!(
            selected(&app, PaneId::Main),
            Some((13..14, LINE)),
            "a range grown with shift goes"
        );
        key(&mut app, "v");
        key(&mut app, "h");
        assert_eq!(
            selected(&app, PaneId::Main).map(|(rows, _)| rows),
            Some(6..14),
            "a sticky one stretches"
        );
    }

    #[test]
    fn reads_the_rest_of_a_diff_for_the_next_file() {
        let mut diff = forty_hunks(&[]);
        diff.extend(
            [
                "diff --git a/file2 b/file2",
                "--- a/file2",
                "+++ b/file2",
                "@@ -1,3 +1,3 @@",
                " one",
                "-two",
                "+TWO",
                " three",
            ]
            .map(|text| (text.to_owned(), String::new())),
        );
        let rows = plain_rows(&diff, 0);
        let file2 = rows.len() - 8;
        let mut app = focused_on(rows[..100].to_vec(), false);
        let request = app
            .main
            .shown
            .as_ref()
            .map(|shown| shown.diff.request.clone());
        let Some(request) = request else {
            panic!("the main pane shows the diff");
        };
        let first_change = selected(&app, PaneId::Main);
        let effects = key(&mut app, "n");
        assert!(
            effects.contains(&Effect::ReadRender {
                pane: PaneId::Main,
                rows: usize::MAX
            }),
            "{effects:?}"
        );
        assert_eq!(selected(&app, PaneId::Main), first_change);
        rendered(&mut app, &request, 0, rows, true);
        assert_eq!(
            selected(&app, PaneId::Main),
            Some((file2..file2 + 1, LINE)),
            "once it is read"
        );
        let page = app.page(PaneId::Main);
        assert!((app.main.offset..app.main.offset + page).contains(&file2));
    }

    #[test]
    fn brings_a_file_gone_to_the_top_unless_it_is_in_view() {
        let mut diff = forty_hunks(&[]);
        for name in ["file2", "file3"] {
            diff.extend(
                [
                    format!("diff --git a/{name} b/{name}"),
                    format!("--- a/{name}"),
                    format!("+++ b/{name}"),
                    "@@ -1,3 +1,3 @@".into(),
                    " one".into(),
                    "-two".into(),
                    "+TWO".into(),
                    " three".into(),
                ]
                .map(|text| (text, String::new())),
            );
        }
        let rows = plain_rows(&diff, 0);
        let (file2, file3) = (rows.len() - 16, rows.len() - 8);
        let mut app = focused_on(rows, true);
        let page = app.page(PaneId::Main);
        key(&mut app, "n");
        assert_eq!(
            (app.main.offset, selected(&app, PaneId::Main)),
            (file2.min(diff.len() - page), Some((file2..file2 + 1, LINE))),
            "at the top, as far as the diff goes"
        );
        let offset = app.main.offset;
        key(&mut app, "n");
        assert_eq!(
            (app.main.offset, selected(&app, PaneId::Main)),
            (offset, Some((file3..file3 + 1, LINE))),
            "in view already, the view stays"
        );
        key(&mut app, "N");
        key(&mut app, "N");
        assert_eq!(
            (app.main.offset, selected(&app, PaneId::Main)),
            (0, Some((0..1, LINE)))
        );
    }

    #[test]
    fn stages_the_selected_line_and_carries_on_at_the_next_change() {
        let mut config = Config::default();
        config.gui.use_hunk_mode_in_diff_view = false;
        let mut app = configured_app(config);
        let effects = snapshot(&mut app, vec![file(b" M", "file1")]);
        let diff = text_rows(TWO_ADDITIONS_AND_A_CHANGE);
        let request = render_into(&effects, PaneId::Main);
        rendered(&mut app, &request, 0, diff.clone(), true);
        let request = render_into(&key(&mut app, "0"), PaneId::Main);
        rendered(&mut app, &request, 0, diff, true);
        assert_eq!(selected(&app, PaneId::Main), Some((6..7, LINE)), "+ADD1");
        let left = "\
diff --git a/file1 b/file1
index 3333333..2222222 100644
--- a/file1
+++ b/file1
@@ -1,5 +1,6 @@
 one
 ADD1
+ADD2
 two
 three
 four
@@ -8,4 +9,4 @@
 seven
 eight
-nine
+NINE
 ten
";
        let effects = stage_and_render(
            &mut app,
            vec![file(b"MM", "file1")],
            &[(PaneId::Main, left), (PaneId::Secondary, "")],
        );
        assert_eq!(
            effects,
            [Effect::Core(Command::Change(Change::Stage(vec![
                SelectedLines {
                    file: PaneFile {
                        path: "file1".into(),
                        previous_path: None,
                        side: DiffSide::Unstaged,
                    },
                    lines: vec![ChangeLine {
                        line: 2,
                        deleted: false
                    }],
                }
            ])))]
        );
        assert_eq!(selected(&app, PaneId::Main), Some((7..8, LINE)), "+ADD2");
    }

    #[test]
    fn follows_the_staged_lines_into_the_staged_pane_when_nothing_else_is_left() {
        let (mut app, effects) = app_with(vec![file(b" M", "file1")]);
        let diff = "\
diff --git a/file1 b/file1
--- a/file1
+++ b/file1
@@ -1,2 +1,2 @@
 one
-two
+TWO
";
        rendered(
            &mut app,
            &render_into(&effects, PaneId::Main),
            0,
            text_rows(diff),
            true,
        );
        let request = render_into(&key(&mut app, "0"), PaneId::Main);
        rendered(&mut app, &request, 0, text_rows(diff), true);
        assert_eq!(selected(&app, PaneId::Main), Some((5..7, HUNK)));
        stage_and_render(
            &mut app,
            vec![file(b"M ", "file1")],
            &[(PaneId::Secondary, diff)],
        );
        assert_eq!(app.pane_area(PaneId::Main), None);
        assert_eq!(app.focused_pane, PaneId::Secondary);
        assert_eq!(selected(&app, PaneId::Secondary), Some((5..7, HUNK)));
    }

    /// A file of 40 lines `line01` to `line40` with `changed` ones capitalised, as git diffs it
    /// with `context` lines of context around each change.
    fn changed_lines(context: usize, changed: &[usize]) -> String {
        let mut diff = String::from("diff --git a/file1 b/file1\n--- a/file1\n+++ b/file1\n");
        for &line in changed {
            let first = line.saturating_sub(context).max(1);
            let last = (line + context).min(40);
            let count = last - first + 1;
            diff.push_str(&format!("@@ -{first},{count} +{first},{count} @@\n"));
            for at in first..=last {
                if at == line {
                    diff.push_str(&format!("-line{at:02}\n+LINE{at:02}\n"));
                } else {
                    diff.push_str(&format!(" line{at:02}\n"));
                }
            }
        }
        diff
    }

    /// `file1`'s diff with every tenth of its lines from the fifth capitalised, and `inserted`
    /// lines more after its first.
    fn diff_with_lines_above(inserted: usize) -> Vec<Row> {
        let mut diff = String::from("diff --git a/file1 b/file1\n--- a/file1\n+++ b/file1\n");
        if inserted > 0 {
            diff.push_str(&format!("@@ -1,1 +1,{} @@\n line001\n", 1 + inserted));
            for at in 0..inserted {
                diff.push_str(&format!("+inserted{at}\n"));
            }
        }
        for changed in (15..400).step_by(10) {
            let first = changed - 3;
            diff.push_str(&format!("@@ -{first},7 +{},7 @@\n", first + inserted));
            for at in first..changed + 4 {
                if at == changed {
                    diff.push_str(&format!("-line{at:03}\n+LINE{at:03}\n"));
                } else {
                    diff.push_str(&format!(" line{at:03}\n"));
                }
            }
        }
        text_rows(&diff)
    }

    /// The diff of a new `file1` of 200 lines, with `inserted` lines more after its first.
    fn new_file_with_lines_above(inserted: usize) -> Vec<Row> {
        let mut diff = format!(
            "diff --git a/file1 b/file1\n--- /dev/null\n+++ b/file1\n@@ -0,0 +1,{} @@\n+line001\n",
            200 + inserted
        );
        for at in 0..inserted {
            diff.push_str(&format!("+inserted{at}\n"));
        }
        for at in 2..=200 {
            diff.push_str(&format!("+line{at:03}\n"));
        }
        text_rows(&diff)
    }

    fn top_row(app: &App) -> Option<String> {
        row_text(app, app.main.offset)
    }

    #[test]
    fn keeps_scrolling_done_while_a_refresh_renders() {
        let (mut app, effects) = app_with(vec![file(b" M", "file1")]);
        rendered(
            &mut app,
            &render_request(&effects),
            0,
            diff_with_lines_above(0),
            true,
        );
        app.main.offset = 100;
        let again = refresh(&mut app);
        key(&mut app, "J");
        let scrolled = top_row(&app);
        rendered(&mut app, &again, 0, diff_with_lines_above(0), true);
        assert_eq!(top_row(&app), scrolled);
    }

    #[test]
    fn stays_on_the_line_when_lines_are_inserted_above_it() {
        for diff in [diff_with_lines_above, new_file_with_lines_above] {
            let (mut app, effects) = app_with(vec![file(b" M", "file1")]);
            rendered(&mut app, &render_request(&effects), 0, diff(0), true);
            app.main.offset = 100;
            let top = top_row(&app);
            let again = refresh(&mut app);
            rendered(&mut app, &again, 0, diff(7), true);
            assert_eq!(top_row(&app), top);
        }
    }

    #[test]
    fn shows_what_is_added_at_the_top_to_whoever_is_there() {
        let (mut app, effects) = app_with(vec![file(b" M", "file1")]);
        let request = render_request(&effects);
        rendered(&mut app, &request, 0, diff_with_lines_above(0), true);
        let again = refresh(&mut app);
        rendered(&mut app, &again, 0, diff_with_lines_above(7), true);
        assert_eq!(app.main.offset, 0);
    }

    #[test]
    fn shows_a_long_diff_before_all_is_read_when_the_line_looked_at_goes() {
        let (mut app, effects) = app_with(vec![file(b" M", "file1")]);
        let request = render_request(&effects);
        let mut rows = new_file_with_lines_above(0);
        rendered(&mut app, &request, 0, rows.clone(), true);
        app.main.offset = 50;
        let page = app.page(PaneId::Main);
        rows[50 + page / 2] = text_row("+edited", Vec::new());
        let again = refresh(&mut app);
        read(&mut app, &again, &rows, 0, 50 + 2 * page);
        assert!(app.main.pending_request().is_none());
        assert_eq!(app.main.offset, 50);
    }

    #[test]
    fn keeps_a_range_whose_end_is_not_read_yet() {
        let rows = new_file_with_lines_above(0);
        let mut app = focused_on(rows.clone(), true);
        let selection = Selection {
            cursor: 10,
            anchor: 150,
            mode: selection::Mode::Range {
                sticky: true,
                blocks: None,
            },
        };
        app.main.selection = Some(selection);
        app.main.offset = 5;
        let again = refresh(&mut app);
        let wanted = 5 + 2 * app.page(PaneId::Main);
        assert!(wanted < 150);
        read(&mut app, &again, &rows, 0, wanted);
        rendered(&mut app, &again, wanted, rows[wanted..].to_vec(), true);
        assert_eq!(app.main.selection, Some(selection));
    }

    #[test]
    fn carries_on_after_staging_only_in_a_render_started_since() {
        let changes = [5, 15, 25, 35];
        let before = text_rows(&changed_lines(3, &changes));
        let mut app = focused_on(before.clone(), true);
        let outdated = render_into(
            &snapshot(&mut app, vec![file(b"MM", "file1")]),
            PaneId::Main,
        );
        key(&mut app, "<space>");
        app.update(Message::Core(Event::Staged(Ok(Vec::new()))));
        snapshot(&mut app, vec![file(b"MM", "file1")]);
        rendered(&mut app, &outdated, 0, before, true);
        assert!(app.carry_on.is_some(), "what was staged still shows");
        let again = pending_request(&app);
        let after = text_rows(&changed_lines(3, &changes[1..]));
        rendered(&mut app, &again, 0, after, true);
        assert!(app.carry_on.is_none());
        let cursor = app.main.selection.map(|selection| selection.cursor);
        assert_eq!(
            cursor.and_then(|row| row_text(&app, row)).as_deref(),
            Some("-line15")
        );
    }

    #[test]
    fn scrolls_past_what_is_read_while_a_refresh_renders() {
        let (mut app, effects) = app_with(vec![file(b" M", "file1")]);
        let rows = diff_with_lines_above(0);
        let page = app.page(PaneId::Main);
        read(&mut app, &render_request(&effects), &rows, 0, 2 * page);
        let again = refresh(&mut app);
        let mut effects = Vec::new();
        for _ in 0..page {
            effects.extend(key(&mut app, "J"));
        }
        let scrolled = app.main.offset;
        effects.extend(read(&mut app, &again, &rows, 0, 2 * page));
        assert_eq!(app.main.offset, scrolled);
        assert!(
            effects.iter().any(
                |effect| matches!(effect, Effect::ReadRender { rows, .. } if *rows > 2 * page)
            ),
            "{effects:?}"
        );
    }

    #[test]
    fn renders_again_for_a_refresh_that_comes_while_it_renders() {
        let (mut app, effects) = app_with(vec![file(b" M", "file1")]);
        rendered(
            &mut app,
            &render_request(&effects),
            0,
            diff_with_lines_above(0),
            true,
        );
        let again = refresh(&mut app);
        let effects = app.update(Message::Core(Event::Refreshed(Ok(Box::new(
            empty_snapshot(vec![file(b" M", "file1")]),
        )))));
        assert!(renders(&effects).is_empty(), "one at a time");
        let effects = app.update(Message::Rendered {
            pane: PaneId::Main,
            request: again,
            update: Ok(Update {
                from: 0,
                rows: diff_with_lines_above(0),
                images: Vec::new(),
                done: true,
            }),
        });
        assert_eq!(renders(&effects).len(), 1);
    }

    fn stamped(status: &[u8; 2], stamp: u64) -> File {
        File {
            stamp: Some(stamp),
            ..file(status, "file1")
        }
    }

    #[test]
    fn renders_again_only_for_a_refresh_that_finds_the_files_changed() {
        let (mut app, effects) = app_with(vec![stamped(b" M", 1)]);
        let page = app.page(PaneId::Main);
        let rows = diff_with_lines_above(0);
        read(&mut app, &render_request(&effects), &rows, 0, 2 * page);
        assert_eq!(renders(&snapshot(&mut app, vec![stamped(b" M", 1)])), []);
        assert!(
            key(&mut app, "J")
                .iter()
                .any(|effect| matches!(effect, Effect::ReadRender { .. })),
            "it is still read"
        );
        let effects = snapshot(&mut app, vec![stamped(b" M", 2)]);
        assert_eq!(renders(&effects).len(), 1);
    }

    /// How many rows the render that `effects` start is to read.
    fn rows_wanted(effects: &[Effect]) -> usize {
        let wanted = effects.iter().find_map(|effect| match effect {
            Effect::Render { rows_wanted, .. } => Some(*rows_wanted),
            _ => None,
        });
        wanted.expect("a render")
    }

    #[test]
    fn reads_uncommitted_changes_ahead_unless_each_refresh_renders_them() {
        for (stamp, reads_ahead) in [(Some(1), true), (None, false)] {
            let changed = File {
                stamp,
                ..file(b" M", "file1")
            };
            let (mut app, effects) = app_with(vec![changed]);
            let request = render_request(&effects);
            let height = 2 * app.page(PaneId::Main);
            let effects = read(&mut app, &request, &rows(height, "a"), 0, height);
            let asked = matches!(effects[..], [Effect::ReadRender { rows, .. }] if rows > height);
            assert_eq!(asked, reads_ahead, "{effects:?}");
        }
    }

    #[test]
    fn reads_a_changed_diff_as_far_as_it_was_read_up_to_a_limit() {
        let (mut app, mut effects) = app_with(vec![stamped(b" M", 1)]);
        for (stamp, height, wanted) in [(2, 5_000, 5_000), (3, 50_000, 10_000)] {
            let request = render_request(&effects);
            read(&mut app, &request, &rows(height, "a"), 0, height);
            effects = snapshot(&mut app, vec![stamped(b" M", stamp)]);
            assert_eq!(rows_wanted(&effects), wanted);
        }
        let request = render_request(&effects);
        read(&mut app, &request, &rows(9_999, "a"), 0, 9_999);
        assert_eq!(app.main.pending_request(), Some(&request), "not shown yet");
    }

    #[test]
    fn shows_what_a_change_adds_at_the_top_to_whoever_is_there() {
        let (mut app, effects) = app_with(vec![stamped(b" M", 1)]);
        let request = render_request(&effects);
        rendered(&mut app, &request, 0, diff_with_lines_above(0), true);
        let again = render_request(&snapshot(&mut app, vec![stamped(b" M", 2)]));
        rendered(&mut app, &again, 0, diff_with_lines_above(7), true);
        assert_eq!(app.main.offset, 0);
    }

    #[test]
    fn renders_what_changes_while_it_renders_once_more() {
        let (mut app, effects) = app_with(vec![stamped(b" M", 1)]);
        let first = render_request(&effects);
        for stamp in [1, 2, 3] {
            let effects = snapshot(&mut app, vec![stamped(b" M", stamp)]);
            assert_eq!(renders(&effects), [], "one at a time");
        }
        rendered(&mut app, &first, 0, diff_with_lines_above(0), true);
        let second = pending_request(&app);
        assert_ne!(second.version, first.version);
        rendered(&mut app, &second, 0, diff_with_lines_above(1), true);
        assert_eq!(app.main.pending_request(), None);
        assert_eq!(renders(&snapshot(&mut app, vec![stamped(b" M", 3)])), []);
    }

    #[test]
    fn renders_a_diff_again_whose_render_was_stopped_before_its_end() {
        let files = || {
            ["a", "b"].map(|path| File {
                stamp: Some(1),
                ..file(b" M", path)
            })
        };
        for (done, renders_again) in [(false, 1), (true, 0)] {
            let (mut app, effects) = app_with(files().to_vec());
            let count = 2 * app.page(PaneId::Main);
            rendered(
                &mut app,
                &render_request(&effects),
                0,
                rows(count, "a"),
                done,
            );
            assert_eq!(renders(&key(&mut app, "j")).len(), 1);
            assert_eq!(renders(&key(&mut app, "k")).len(), renders_again, "{done}");
        }
    }

    #[test]
    fn carries_on_after_staging_that_changed_nothing() {
        let changes = [5, 15];
        let (mut app, effects) = app_with(vec![stamped(b" M", 1)]);
        let rows = text_rows(&changed_lines(3, &changes));
        rendered(&mut app, &render_request(&effects), 0, rows, true);
        key(&mut app, "<enter>");
        key(&mut app, "<space>");
        assert!(app.carry_on.is_some());
        app.update(Message::Core(Event::Staged(Ok(Vec::new()))));
        snapshot(&mut app, vec![stamped(b" M", 1)]);
        assert!(app.carry_on.is_none(), "or nothing more could be staged");
    }

    #[test]
    fn keeps_the_selected_line_where_it_is_as_the_context_changes() {
        let changes = [5, 15, 25, 35];
        let mut app = focused_on(text_rows(&changed_lines(3, &changes)), true);
        for _ in 0..3 {
            key(&mut app, "l");
        }
        let line35 = |context| {
            changed_lines(context, &changes)
                .lines()
                .position(|line| line == "-line35")
                .unwrap_or_default()
        };
        assert_eq!(
            selected(&app, PaneId::Main),
            Some((line35(3)..line35(3) + 1, LINE))
        );
        let row_on_screen = line35(3) - app.main.offset;
        for (keys, context) in [(&["}"][..], 4), (&["{", "{"][..], 2)] {
            let mut effects = Vec::new();
            for label in keys {
                effects = key(&mut app, label);
            }
            assert_eq!(
                shown_status(&app),
                Some(format!("Changed diff context size to {context}"))
            );
            assert!(
                effects.contains(&Effect::Core(Command::SetDiffSettings(DiffSettings {
                    context: u32::try_from(context).unwrap_or(u32::MAX),
                    ..DiffSettings::default()
                }))),
                "{effects:?}"
            );
            let request = render_into(&effects, PaneId::Main);
            assert_eq!(
                request.settings.context,
                u32::try_from(context).unwrap_or(u32::MAX)
            );
            rendered(
                &mut app,
                &request,
                0,
                text_rows(&changed_lines(context, &changes)),
                true,
            );
            let line = line35(context);
            assert_eq!(
                selected(&app, PaneId::Main),
                Some((line..line + 1, LINE)),
                "-line35 at {context}"
            );
            assert_eq!(
                app.main.offset,
                line.saturating_sub(row_on_screen),
                "on the same row, as far as the top allows"
            );
        }
    }

    #[test]
    fn shows_what_the_panel_that_takes_focus_has_selected() {
        let mut app = commits_panel(3);
        app.branches.items = vec![branch("main", true)];
        let log = render_into(&key(&mut app, "3"), PaneId::Main).source;
        assert!(matches!(log, Source::Log { .. }), "{log:?}");
        let commit = render_into(&key(&mut app, "4"), PaneId::Main).source;
        assert_eq!(commit, Source::Commit("c0".into()));
        key(&mut app, "2");
        assert_eq!(key(&mut app, "1"), [], "both show the files' changes");
    }

    #[test]
    fn goes_through_the_logs_of_all_branches_until_another_panel_has_focus() {
        let mut app = commits_panel(3);
        let shown = |effects: &[Effect]| match render_into(effects, PaneId::Main).source {
            Source::AllBranchesLog(command) => command,
            source => panic!("{source:?}"),
        };
        app.config.git.all_branches_log_cmds = ["git one", "", "git two", "git one"]
            .map(String::from)
            .to_vec();
        key(&mut app, "1");
        assert!(app.diffs_files());
        for (pressed, command, title) in [
            ("a", "git one", "Log 1 of 2"),
            ("a", "git two", "Log 2 of 2"),
            ("a", "git one", "Log 1 of 2"),
            ("A", "git two", "Log 2 of 2"),
        ] {
            let effects = key(&mut app, pressed);
            assert_eq!(shown(&effects).as_deref(), Some(command));
            assert_eq!(app.pane_title(PaneId::Main), title);
        }
        app.show_selected_diff();
        let refreshed = pending_request(&app).source;
        assert_eq!(refreshed, Source::AllBranchesLog(Some("git two".into())));

        let effects = key(&mut app, "4");
        assert_eq!(
            render_into(&effects, PaneId::Main).source,
            Source::Commit("c0".into())
        );
        key(&mut app, "1");
        assert!(app.diffs_files(), "as before it was asked for");
        assert_eq!(
            shown(&key(&mut app, "a")).as_deref(),
            Some("git two"),
            "the last shown"
        );
    }

    #[test]
    fn shows_its_own_log_of_all_branches_without_commands_for_one() {
        let mut app = commits_panel(3);
        key(&mut app, "1");
        let source = render_into(&key(&mut app, "a"), PaneId::Main).source;
        assert_eq!(source, Source::AllBranchesLog(None));
        assert_eq!(app.pane_title(PaneId::Main), "Log");
        assert_eq!(key(&mut app, "a"), [], "there is no other to show");
    }

    #[test]
    fn shows_the_log_of_all_branches_in_place_of_changes() {
        let (mut app, _) = app_with(vec![file(b" M", "a")]);
        app.config.gui.status_panel_view = StatusPanelView::AllBranchesLog;
        let effects = key(&mut app, "1");
        let source = render_into(&effects, PaneId::Main).source;
        assert!(matches!(source, Source::AllBranchesLog(_)), "{source:?}");
        assert_eq!(app.pane_title(PaneId::Main), "Log");
        let effects = key(&mut app, "2");
        let source = render_into(&effects, PaneId::Main).source;
        assert_eq!(source, Source::Side(DiffSide::Unstaged));
    }

    #[test]
    fn opens_the_diff_shown_in_the_diff_tool() {
        let opened = |app: &mut App| match &key(app, "<c-t>")[..] {
            [
                Effect::GiveTerminal(TerminalUser::DiffTool {
                    source,
                    paths,
                    is_of_one_file,
                }),
            ] => (source.clone(), paths.to_vec(), *is_of_one_file),
            effects => panic!("{effects:?}"),
        };
        let (mut app, _) = app_with(vec![file(b"MM", "dir/both"), file(b"M ", "dir/staged")]);
        let staged = Source::Side(DiffSide::Staged);
        let unstaged = Source::Side(DiffSide::Unstaged);
        assert_eq!(
            opened(&mut app),
            (unstaged.clone(), vec!["dir".into()], false)
        );
        key(&mut app, "j");
        assert_eq!(opened(&mut app), (unstaged, vec!["dir/both".into()], true));
        key(&mut app, "j");
        assert_eq!(opened(&mut app), (staged, vec!["dir/staged".into()], true));

        let mut app = app_with_commits(3, Some(300));
        key(&mut app, "4");
        let commit = Source::Commit("c0".into());
        assert_eq!(opened(&mut app), (commit, vec![], false));

        let (mut app, _) = app_with(vec![]);
        assert_eq!(key(&mut app, "<c-t>"), []);
        assert!(app.notice.is_some());
    }

    #[test]
    fn changes_how_alike_files_are_for_a_rename() {
        let mut app = focused_on(text_rows(&changed_lines(3, &[5])), true);
        let effects = key(&mut app, ")");
        assert_eq!(
            shown_status(&app).as_deref(),
            Some("Changed rename similarity threshold to 55%")
        );
        let settings = DiffSettings {
            rename_threshold: 55,
            ..DiffSettings::default()
        };
        assert!(effects.contains(&Effect::Core(Command::SetDiffSettings(settings))));
        assert_eq!(render_into(&effects, PaneId::Main).settings, settings);
        for (pressed, limit) in [(")", 100), ("(", 5)] {
            for _ in 0..30 {
                key(&mut app, pressed);
            }
            assert_eq!(app.config.git.rename_similarity_threshold, limit);
        }
    }

    #[test]
    fn ignores_whitespace_and_shows_it_again() {
        let mut app = focused_on(text_rows(&changed_lines(3, &[5])), true);
        let effects = key(&mut app, "<c-w>");
        assert!(app.config.git.ignore_whitespace_in_diff_view);
        let settings = DiffSettings {
            ignore_whitespace: true,
            ..DiffSettings::default()
        };
        assert!(effects.contains(&Effect::Core(Command::SetDiffSettings(settings))));
        assert_eq!(render_into(&effects, PaneId::Main).settings, settings);
        key(&mut app, "<c-w>");
        assert!(!app.config.git.ignore_whitespace_in_diff_view);
    }

    #[test]
    fn stages_nothing_without_context() {
        let mut app = diff_app(|config| config.git.diff_context_size = 0);
        let request = render_into(&key(&mut app, "0"), PaneId::Main);
        rendered(
            &mut app,
            &request,
            0,
            plain_rows(&forty_hunks(&[]), 0),
            true,
        );
        assert_eq!(key(&mut app, "<space>"), []);
        assert_eq!(
            app.notice.as_deref(),
            Some(
                "Staging or unstaging changes is not possible with a diff context size of 0. \
                 Increase the context using '}'."
            )
        );
    }

    /// The popup's title and prompt, once the lines `effects` discard are found.
    fn asked_to_discard(app: &mut App, effects: &[Effect]) -> (String, String) {
        let [Effect::Core(Command::Change(Change::Discard { op, accepted }))] = effects else {
            panic!("{effects:?}");
        };
        assert_eq!(accepted, &[]);
        app.update(Message::Core(Event::Discarded {
            op: op.clone(),
            result: Err(poorgit_core::LossFailure::Losing(vec![
                DiscardLoss::Lines {
                    paths: vec!["file1".into()],
                    patch: "the patch".into(),
                },
            ])),
        }));
        match app.popups.shown() {
            Some(Popup::Confirm { title, prompt, .. }) => (title.clone(), prompt.clone()),
            popup => panic!("{popup:?}"),
        }
    }

    #[test]
    fn asks_then_discards_the_selected_line_and_carries_on_at_the_next_change() {
        let mut app = focused_on(text_rows(TWO_ADDITIONS_AND_A_CHANGE), true);
        let effects = key(&mut app, "d");
        assert!(
            matches!(
                &effects[..],
                [Effect::Core(Command::Change(Change::Discard { op: DiscardOp::Lines { files, ask: true }, .. }))]
                    if files[0].lines == [ChangeLine { line: 2, deleted: false }]
                        && files[0].file.side == DiffSide::Unstaged
            ),
            "{effects:?}"
        );
        let (title, prompt) = asked_to_discard(&mut app, &effects);
        assert_eq!(title, "Discard lines");
        assert_eq!(
            prompt,
            "This discards the following for good. Are you sure?\n\n\
             - the selected lines of: file1"
        );
        assert_eq!(key(&mut app, "<esc>"), []);
        assert!(
            app.carry_on.is_none(),
            "what is selected can still be staged"
        );

        let effects = key(&mut app, "d");
        asked_to_discard(&mut app, &effects);
        let effects = key(&mut app, "<enter>");
        let [Effect::Core(Command::Change(Change::Discard { op, accepted }))] = &effects[..] else {
            panic!("{effects:?}");
        };
        assert_eq!(accepted.len(), 1);
        assert_eq!(key(&mut app, "d"), [], "the diff on screen is out of date");
        let discarded = Message::Core(Event::Discarded {
            op: op.clone(),
            result: Ok(()),
        });
        assert_eq!(app.update(discarded), []);
        let renders = snapshot(&mut app, vec![file(b" M", "file1")]);
        let left = TWO_ADDITIONS_AND_A_CHANGE
            .replace("+ADD1\n", "")
            .replace("+1,6", "+1,5")
            .replace("+9,4", "+8,4");
        let request = render_into(&renders, PaneId::Main);
        rendered(&mut app, &request, 0, text_rows(&left), true);
        assert_eq!(selected(&app, PaneId::Main), Some((6..7, LINE)), "+ADD2");
    }

    #[test]
    fn discards_lines_without_asking_if_configured() {
        let mut app = focused_on(text_rows(TWO_ADDITIONS_AND_A_CHANGE), true);
        app.config.gui.skip_discard_change_warning = true;
        let effects = key(&mut app, "d");
        let [
            Effect::Core(Command::Change(Change::Discard {
                op: op @ DiscardOp::Lines { ask: false, .. },
                ..
            })),
        ] = &effects[..]
        else {
            panic!("{effects:?}");
        };
        app.update(Message::Core(Event::Discarded {
            op: op.clone(),
            result: Err(poorgit_core::LossFailure::Failed("it failed".into())),
        }));
        assert!(matches!(app.popups.shown(), Some(Popup::Alert { .. })));
        key(&mut app, "<esc>");
        assert!(matches!(
            key(&mut app, "<space>")[..],
            [Effect::Core(Command::Change(Change::Stage(_)))]
        ));
    }

    #[test]
    fn stages_again_after_discarding_the_last_change() {
        let mut app = focused_on(text_rows(TWO_ADDITIONS_AND_A_CHANGE), true);
        app.config.gui.skip_discard_change_warning = true;
        let effects = key(&mut app, "d");
        let [Effect::Core(Command::Change(Change::Discard { op, .. }))] = &effects[..] else {
            panic!("{effects:?}");
        };
        app.update(Message::Core(Event::Discarded {
            op: op.clone(),
            result: Ok(()),
        }));
        snapshot(&mut app, Vec::new());
        let renders = snapshot(&mut app, vec![file(b" M", "file1")]);
        let diff = || text_rows(TWO_ADDITIONS_AND_A_CHANGE);
        rendered(
            &mut app,
            &render_into(&renders, PaneId::Main),
            0,
            diff(),
            true,
        );
        if !app.main_focused {
            let effects = key(&mut app, "0");
            rendered(
                &mut app,
                &render_into(&effects, PaneId::Main),
                0,
                diff(),
                true,
            );
        }
        assert!(matches!(
            key(&mut app, "<space>")[..],
            [Effect::Core(Command::Change(Change::Stage(_)))]
        ));
    }

    #[test]
    fn unstages_with_discards_key_in_the_staged_pane() {
        let (mut app, effects) = app_with(vec![file(b"M ", "file1")]);
        let diff = || text_rows(TWO_ADDITIONS_AND_A_CHANGE);
        rendered(
            &mut app,
            &render_into(&effects, PaneId::Secondary),
            0,
            diff(),
            true,
        );
        let effects = key(&mut app, "0");
        rendered(
            &mut app,
            &render_into(&effects, PaneId::Secondary),
            0,
            diff(),
            true,
        );
        assert_eq!(app.describe(Action::DiscardLines), Some("Unstage"));
        let effects = key(&mut app, "d");
        assert!(
            matches!(&effects[..], [Effect::Core(Command::Change(Change::Stage(files)))] if files[0].file.side == DiffSide::Staged),
            "{effects:?}"
        );
    }

    #[test]
    fn discards_no_lines_without_context() {
        let mut app = focused_on(text_rows(TWO_ADDITIONS_AND_A_CHANGE), true);
        app.config.git.diff_context_size = 0;
        assert_eq!(key(&mut app, "d"), []);
        assert!(
            app.notice
                .as_deref()
                .is_some_and(|notice| notice.starts_with("Discarding changes is not possible"))
        );
    }

    #[test]
    fn stages_again_only_once_the_last_has_landed() {
        let mut app = diff_app(|_| {});
        let request = render_into(&key(&mut app, "0"), PaneId::Main);
        rendered(
            &mut app,
            &request,
            0,
            plain_rows(&forty_hunks(&[]), 0),
            true,
        );
        assert!(matches!(
            key(&mut app, "<space>")[..],
            [Effect::Core(Command::Change(Change::Stage(_)))]
        ));
        assert_eq!(
            key(&mut app, "<space>"),
            [],
            "the diff on screen is out of date"
        );
        app.update(Message::Core(Event::Staged(Err("it failed".into()))));
        assert_eq!(app.notice.as_deref(), Some("it failed"));
        assert!(matches!(
            key(&mut app, "<space>")[..],
            [Effect::Core(Command::Change(Change::Stage(_)))]
        ));
    }

    #[test]
    fn reads_more_as_it_scrolls() {
        let (mut app, effects) = app_with(vec![file(b" M", "a")]);
        let request = render_request(&effects);
        let page = app.page(PaneId::Main);
        rendered(&mut app, &request, 0, rows(2 * page, "a"), false);
        let mut asked = Vec::new();
        for _ in 0..page {
            asked.extend(key(&mut app, "J"));
        }
        assert!(
            asked.iter().any(
                |effect| matches!(effect, Effect::ReadRender { rows, .. } if *rows > 2 * page)
            ),
            "{asked:?}"
        );
    }

    #[test]
    fn reads_all_of_a_reviewed_files_diff_without_scrolling() {
        let mut app = app_with_review_files(&UNVIEWED);
        let request = app.main.latest_request().expect("a diff").clone();
        let mut height = 2 * app.page(PaneId::Main);
        let read = |app: &mut App, from, count| {
            app.update(Message::Rendered {
                pane: PaneId::Main,
                request: request.clone(),
                update: Ok(Update {
                    from,
                    rows: rows(count, "a"),
                    images: Vec::new(),
                    done: false,
                }),
            })
        };
        let mut effects = read(&mut app, 0, height);
        for _ in 0..3 {
            let [Effect::ReadRender { rows, .. }] = effects[..] else {
                panic!("{effects:?}");
            };
            assert!(rows > height);
            assert_eq!(
                read(&mut app, height, 1),
                [],
                "it asks again once it has them"
            );
            effects = read(&mut app, height + 1, rows - height - 1);
            height = rows;
        }
    }

    #[test]
    fn counts_the_lines_of_a_reviewed_file() {
        let mut app = app_with_review_files(&UNVIEWED);
        let request = app.main.latest_request().expect("a diff").clone();
        let counted_diff = |request: &DiffRequest| CountedDiff {
            range: ("start".to_owned().into(), review_commits(7).head),
            ignore_whitespace: request.settings.ignore_whitespace,
            rename_threshold: request.settings.rename_threshold,
            hides_generated: request.generated.is_hidden(),
        };
        let diff = counted_diff(&request);
        assert_eq!(app.shown_line_counts(PaneId::Main), None);
        let lines = |added, deleted| Some(LineCounts { added, deleted });
        let counted = |diff: &CountedDiff, added| {
            Message::Core(Event::LinesCounted {
                diff: diff.clone(),
                result: Ok(BTreeMap::from([
                    ("src/a.rs".into(), lines(added, 1)),
                    ("src/b.rs".into(), lines(10, 20)),
                ])),
            })
        };
        app.update(counted(&diff, 3));
        assert_eq!(app.shown_line_counts(PaneId::Main), lines(3, 1));
        let effects = key(&mut app, "j");
        assert_eq!(selected_review_path(&app), "src/b.rs");
        assert_eq!(app.shown_line_counts(PaneId::Main), lines(10, 20));
        let counts = |effects: &[Effect]| {
            (effects.iter()).any(|effect| matches!(effect, Effect::Core(Command::CountLines(_))))
        };
        assert!(!counts(&effects), "they are counted once for every file");

        assert!(counts(&key(&mut app, "<ctrl+w>")));
        app.update(counted(&diff, 3));
        assert_eq!(
            app.shown_line_counts(PaneId::Main),
            None,
            "those with whitespace are out of date"
        );
        assert!(counts(&key(&mut app, "<ctrl+g>")), "with generated files");
    }

    #[test]
    fn collapses_the_selected_directory() {
        let (mut app, _) = app_with(vec![file(b" M", "dir/a"), file(b" M", "b")]);
        key(&mut app, "j");
        key(&mut app, "j");
        assert_eq!(
            app.selected_node().map(|node| node.path().to_string()),
            Some("dir".into())
        );
        assert_eq!(app.files.tree.rows().len(), 4);
        key(&mut app, "<enter>");
        assert_eq!(app.files.tree.rows().len(), 3);
    }

    /// The renderer the effects render with: `Some(index)`, or `None` for git's own diff.
    fn rendered_with(effects: &[Effect]) -> Option<usize> {
        render_request(effects).renderer
    }

    #[test]
    fn has_nothing_to_cycle_to_with_one_renderer() {
        let mut app = app_with_renderers(
            vec![diff_renderer("", DiffRendererKind::StdinFilter, "cat")],
            "",
            &[false],
        );
        assert_eq!(renders(&key(&mut app, "|")), []);
        assert_eq!(
            shown_status(&app).as_deref(),
            Some("No other diff renderers configured")
        );
    }

    fn opaque_then_conforming_then_git() -> Vec<DiffRenderer> {
        vec![
            diff_renderer("opaque", DiffRendererKind::ExtDiff, "seq 40"),
            diff_renderer("conforming", DiffRendererKind::StdinFilter, "cat"),
            diff_renderer("git", DiffRendererKind::RawGit, ""),
        ]
    }

    #[test]
    fn cycles_on_from_the_focused_renderer_and_keeps_the_one_cycled_to() {
        let mut app = app_with_renderers(
            opaque_then_conforming_then_git(),
            "conforming",
            &[false, true, false],
        );
        assert_eq!(
            app.main.pending_request().map(|request| request.renderer),
            Some(Some(0))
        );
        assert_eq!(
            rendered_with(&key(&mut app, "0")),
            Some(1),
            "the focused renderer"
        );
        assert!(app.main_focused);
        assert_eq!(rendered_with(&key(&mut app, "|")), Some(2));
        assert_eq!(
            shown_status(&app).as_deref(),
            Some("Diff renderer: git (3 of 3)")
        );
        assert_eq!(
            rendered_with(&key(&mut app, "|")),
            None,
            "opaque can't be acted on, so git's own diff stands in"
        );
        assert_eq!(
            shown_status(&app).as_deref(),
            Some("Diff renderer: opaque (1 of 3)")
        );
        assert_eq!(rendered_with(&key(&mut app, "\\")), Some(2));
        key(&mut app, "<esc>");
        assert_eq!(
            app.main.pending_request().map(|request| request.renderer),
            Some(Some(2)),
            "git was chosen while focused, so it stays"
        );
        assert!(!app.main_focused);
    }

    #[test]
    fn goes_back_to_the_browsing_renderer_when_leaving_the_main_pane() {
        let mut app = app_with_renderers(
            opaque_then_conforming_then_git(),
            "conforming",
            &[false, true, false],
        );
        key(&mut app, "0");
        assert_eq!(rendered_with(&key(&mut app, "<esc>")), Some(0));
    }

    #[test]
    fn falls_back_to_gits_diff_when_the_focused_renderer_is_unsupported() {
        let mut app = app_with_renderers(
            vec![
                diff_renderer("opaque", DiffRendererKind::ExtDiff, "seq 40"),
                diff_renderer("numbered", DiffRendererKind::StdinFilter, "cat -n"),
            ],
            "numbered",
            &[false, false],
        );
        assert_eq!(rendered_with(&key(&mut app, "0")), None);
    }

    #[test]
    fn falls_back_to_gits_diff_when_the_focused_renderer_is_unknown() {
        let mut app = app_with_renderers(
            vec![diff_renderer("opaque", DiffRendererKind::ExtDiff, "seq 40")],
            "nope",
            &[false],
        );
        assert_eq!(rendered_with(&key(&mut app, "0")), None);
    }

    #[test]
    fn keeps_a_renderer_that_speaks_osc_1717_when_focused() {
        let mut app =
            app_with_renderers(opaque_then_conforming_then_git(), "", &[false, true, false]);
        key(&mut app, "|");
        assert_eq!(
            key(&mut app, "0"),
            [],
            "conforming can be acted on as it is"
        );
    }

    #[test]
    fn quits() {
        use crate::task::EndIn;

        for (pressed, end_in) in [
            ("q", EndIn::OpenRepository),
            ("Q", EndIn::StartingDirectory),
        ] {
            let (mut app, _) = app_with(vec![]);
            key(&mut app, pressed);
            assert_eq!(app.quit, Some(end_in));
        }
    }

    const ENTITY: selection::Mode = selection::Mode::Hunk {
        user_enabled: true,
        blocks: Blocks::Entities,
    };

    #[test]
    fn toggles_through_lines_units_and_entities_and_names_the_mode() {
        let mut app = entity_app(vec![file(b" M", "file1")], false, |config| {
            config.gui.use_hunk_mode_in_diff_view = false;
        });
        assert_eq!(app.select_mode_hint(), None, "until a pane is focused");
        key(&mut app, "0");
        assert_eq!(app.select_mode_hint(), Some("Selecting change units"));
        key(&mut app, "a");
        assert_eq!(selected(&app, PaneId::Main), Some((1..5, ENTITY)));
        assert_eq!(app.select_mode_hint(), Some("Selecting entities"));
        key(&mut app, "j");
        assert_eq!(selected(&app, PaneId::Main), Some((5..8, ENTITY)));
        key(&mut app, "k");
        assert_eq!(selected(&app, PaneId::Main), Some((1..5, ENTITY)));
        key(&mut app, "a");
        assert_eq!(selected(&app, PaneId::Main), Some((1..2, LINE)));
        assert_eq!(app.select_mode_hint(), Some("Selecting lines"));
        key(&mut app, "a");
        key(&mut app, "<esc>");
        assert_eq!(
            selected(&app, PaneId::Main),
            Some((2..3, LINE)),
            "escape ends the mode the user chose"
        );
    }

    #[test]
    fn names_the_select_toggle_without_entities() {
        let mut app = diff_app(|_| {});
        key(&mut app, "0");
        assert_eq!(app.select_mode_hint(), Some("Select line-by-line"));
        key(&mut app, "a");
        assert_eq!(app.select_mode_hint(), Some("Select hunks"));
    }

    #[test]
    fn grows_a_range_a_unit_at_a_time() {
        let mut app = entity_app(vec![file(b" M", "file1")], false, |_| {});
        key(&mut app, "0");
        key(&mut app, "<shift+down>");
        let by_unit = selection::Mode::Range {
            sticky: false,
            blocks: Some(Blocks::Hunks),
        };
        assert_eq!(selected(&app, PaneId::Main), Some((2..5, by_unit)));
        key(&mut app, "<shift+down>");
        assert_eq!(selected(&app, PaneId::Main), Some((2..8, by_unit)));
        key(&mut app, "j");
        assert_eq!(
            selected(&app, PaneId::Main),
            Some((3..4, LINE)),
            "a plain move ends it"
        );
    }

    #[test]
    fn names_the_entity_of_the_selected_block_in_the_title() {
        let mut app = entity_app(vec![file(b" M", "file1")], true, |_| {});
        assert_eq!(app.pane_title(PaneId::Main), "Unstaged changes");
        key(&mut app, "0");
        assert_eq!(
            app.pane_title(PaneId::Main),
            "Unstaged changes · fmt::Display for Cart › early"
        );
        key(&mut app, "j");
        key(&mut app, "j");
        assert_eq!(app.pane_title(PaneId::Main), "Unstaged changes · late");
        key(&mut app, "a");
        assert_eq!(selected(&app, PaneId::Main), Some((5..8, ENTITY)));
        assert_eq!(app.pane_title(PaneId::Main), "Unstaged changes · late");
        key(&mut app, "a");
        assert_eq!(
            app.pane_title(PaneId::Main),
            "Unstaged changes",
            "a line names none"
        );
        key(&mut app, "a");
        key(&mut app, "<esc>");
        key(&mut app, "<esc>");
        assert!(!app.main_focused);
        assert_eq!(app.pane_title(PaneId::Main), "Unstaged changes");
    }

    #[test]
    fn keeps_the_entity_mode_across_panes() {
        let mut app = entity_app(vec![file(b"MM", "file1")], false, |config| {
            config.gui.use_hunk_mode_in_diff_view = false;
        });
        key(&mut app, "0");
        key(&mut app, "a");
        key(&mut app, "<tab>");
        assert_eq!(app.focused_pane, PaneId::Secondary);
        assert_eq!(selected(&app, PaneId::Secondary), Some((1..5, ENTITY)));
        assert_eq!(app.select_mode_hint(), Some("Selecting entities"));
    }

    #[test]
    fn carries_units_into_a_pane_without_entities() {
        let mut config = Config::default();
        config.gui.use_hunk_mode_in_diff_view = false;
        let mut app = configured_app(config);
        let effects = snapshot(&mut app, vec![file(b"MM", "file1")]);
        let main = render_into(&effects, PaneId::Main);
        rendered(&mut app, &main, 0, entity_rows(false), true);
        let secondary = render_into(&effects, PaneId::Secondary);
        rendered(
            &mut app,
            &secondary,
            0,
            plain_rows(&forty_hunks(&[]), 0),
            true,
        );
        key(&mut app, "0");
        key(&mut app, "a");
        key(&mut app, "<tab>");
        assert_eq!(selected(&app, PaneId::Secondary), Some((8..10, USER_HUNK)));
    }

    #[test]
    fn keeps_a_unit_selected_across_a_refresh_rather_than_its_entitys_header() {
        let mut app = entity_app(vec![file(b" M", "file1")], false, |_| {});
        key(&mut app, "0");
        assert_eq!(selected(&app, PaneId::Main), Some((2..4, UNIT)));
        let request = pending_request(&app);
        rendered(&mut app, &request, 0, entity_rows(false), true);
        let request = refresh(&mut app);
        rendered(&mut app, &request, 0, entity_rows(false), true);
        assert_eq!(
            selected(&app, PaneId::Main),
            Some((2..4, UNIT)),
            "the header's span starts on +THREE's line"
        );
    }

    #[test]
    fn keeps_a_unit_selected_across_a_refresh_when_its_entity_changes_only_it() {
        // As semdiff draws an entity with one changed line: the header's span is the unit's.
        let id = "file1::fn::f";
        let header = format!("1;s;;{id};file1");
        let unit = format!("1;s;1;{id};file1");
        let rows = || {
            rows_with_records(&[
                ("FILE file1", &["1;f;;;file1"]),
                ("ENTITY f", &[&header, "1;e;3-3;3-3;file1"]),
                ("  fn f() {", &[&header, "1;c;2;2;file1"]),
                ("~ THREE", &[&unit, "1;e;3-3;3-3;file1"]),
                ("  }", &[&header, "1;c;4;4;file1"]),
            ])
        };
        let mut app = entity_app_showing(vec![file(b" M", "file1")], rows(), |config| {
            config.gui.use_hunk_mode_in_diff_view = false;
        });
        key(&mut app, "0");
        assert_eq!(selected(&app, PaneId::Main), Some((3..4, UNIT)));
        let request = pending_request(&app);
        rendered(&mut app, &request, 0, rows(), true);
        let request = refresh(&mut app);
        rendered(&mut app, &request, 0, rows(), true);
        assert_eq!(selected(&app, PaneId::Main), Some((3..4, UNIT)));
    }

    /// Rows with these texts and OSC 1717 payloads.
    fn rows_with_records(rows: &[(&str, &[&str])]) -> Vec<Row> {
        rows.iter()
            .map(|(text, payloads)| {
                let records = payloads
                    .iter()
                    .filter_map(|payload| osc1717e::parse(payload))
                    .collect();
                text_row(text, records)
            })
            .collect()
    }

    fn file1_entity(side: DiffSide, entity: &str, units: &[u32]) -> EntityStaging {
        EntityStaging {
            file: PaneFile {
                path: "file1".into(),
                previous_path: None,
                side,
            },
            entity: entity.into(),
            units: units.to_vec(),
        }
    }

    fn stages(stagings: Vec<EntityStaging>) -> Vec<Effect> {
        vec![Effect::Core(Command::Change(Change::StageEntities {
            renderer: 0,
            stagings,
        }))]
    }

    const LATE: &str = "file1::fn::late";

    #[test]
    fn stages_the_selected_unit_or_entity_with_select() {
        let mut app = entity_app(vec![file(b" M", "file1")], false, |_| {});
        key(&mut app, "0");
        assert_eq!(
            key(&mut app, "<space>"),
            stages(vec![file1_entity(DiffSide::Unstaged, EARLY, &[1])])
        );
        let mut app = entity_app(vec![file(b" M", "file1")], false, |_| {});
        key(&mut app, "0");
        key(&mut app, "j");
        assert_eq!(
            key(&mut app, "<space>"),
            stages(vec![file1_entity(DiffSide::Unstaged, EARLY, &[2])]),
            "a `~` row alone"
        );
        let mut app = entity_app(vec![file(b" M", "file1")], false, |_| {});
        key(&mut app, "0");
        key(&mut app, "a");
        key(&mut app, "j");
        assert_eq!(
            key(&mut app, "<space>"),
            stages(vec![file1_entity(DiffSide::Unstaged, LATE, &[])])
        );
    }

    #[test]
    fn stages_the_units_of_a_range() {
        let mut app = entity_app(vec![file(b" M", "file1")], false, |_| {});
        key(&mut app, "0");
        key(&mut app, "<shift+down>");
        assert_eq!(
            key(&mut app, "<space>"),
            stages(vec![file1_entity(DiffSide::Unstaged, EARLY, &[1, 2])])
        );
    }

    #[test]
    fn stages_a_unit_whose_rows_are_apart_without_the_one_between() {
        let mut rows = entity_rows(false);
        rows.swap(3, 4);
        let mut app = entity_app_showing(vec![file(b" M", "file1")], rows, |_| {});
        key(&mut app, "0");
        assert_eq!(
            key(&mut app, "<space>"),
            stages(vec![file1_entity(DiffSide::Unstaged, EARLY, &[1])])
        );
    }

    #[test]
    fn stages_an_entity_or_a_unit_of_the_selected_line() {
        let mut app = entity_app(vec![file(b" M", "file1")], false, |_| {});
        key(&mut app, "0");
        key(&mut app, "a");
        key(&mut app, "a");
        for _ in 0..5 {
            key(&mut app, "j");
        }
        assert_eq!(app.pane(PaneId::Main).selection.map(|s| s.cursor), Some(6));
        assert_eq!(
            key(&mut app, "s"),
            stages(vec![file1_entity(DiffSide::Unstaged, LATE, &[])])
        );
        app.carry_on = None;
        assert_eq!(
            key(&mut app, "u"),
            stages(vec![file1_entity(DiffSide::Unstaged, LATE, &[1])])
        );
    }

    #[test]
    fn unstages_from_the_staged_pane() {
        let mut app = entity_app(vec![file(b"MM", "file1")], false, |_| {});
        key(&mut app, "0");
        key(&mut app, "<tab>");
        assert_eq!(
            key(&mut app, "<space>"),
            stages(vec![file1_entity(DiffSide::Staged, EARLY, &[1])])
        );
        app.carry_on = None;
        assert_eq!(
            key(&mut app, "s"),
            stages(vec![file1_entity(DiffSide::Staged, EARLY, &[])])
        );
    }

    #[test]
    fn stages_by_entity_with_only_an_entity_stage_command() {
        let mut app = entity_app(vec![file(b" M", "file1")], false, |config| {
            let renderer = &mut config.git.diff_renderers[0];
            renderer.entity_patch_command.clear();
            renderer.entity_stage_command = "stage {{ entity }}".into();
        });
        key(&mut app, "0");
        assert_eq!(
            key(&mut app, "s"),
            stages(vec![file1_entity(DiffSide::Unstaged, EARLY, &[])])
        );
    }

    #[test]
    fn says_why_it_cant_stage_by_entity() {
        let mut app = entity_app(vec![file(b" M", "file1")], false, |config| {
            config.git.diff_renderers[0].entity_patch_command.clear();
        });
        key(&mut app, "0");
        assert_eq!(key(&mut app, "s"), []);
        assert_eq!(
            app.notice.as_deref(),
            Some("The diff renderer has no entityStageCommand or entityPatchCommand")
        );
        assert_eq!(key(&mut app, "u"), []);
        assert_eq!(
            app.notice.as_deref(),
            Some("The diff renderer has no entityStageCommand or entityPatchCommand")
        );
        assert!(
            matches!(
                key(&mut app, "<space>")[..],
                [Effect::Core(Command::Change(Change::Stage(_)))]
            ),
            "a unit is staged by its lines"
        );

        let mut app = entity_app(vec![file(b" M", "file1")], false, |_| {});
        key(&mut app, "0");
        key(&mut app, "a");
        key(&mut app, "a");
        assert_eq!(key(&mut app, "k"), [], "on the file's header");
        assert_eq!(key(&mut app, "s"), []);
        assert_eq!(
            app.notice.as_deref(),
            Some("The diff renderer doesn't say which entity the selected rows belong to")
        );
    }

    #[test]
    fn shows_the_warnings_the_command_gave() {
        let mut app = entity_app(vec![file(b" M", "file1")], false, |_| {});
        let effects = app.update(Message::Core(Event::Staged(Ok(vec![
            "usesIntroduced: NINE is used by nothing staged".into(),
        ]))));
        assert!(
            matches!(effects[..], [Effect::ExpireStatus { .. }]),
            "{effects:?}"
        );
        assert_eq!(
            shown_status(&app).as_deref(),
            Some("usesIntroduced: NINE is used by nothing staged")
        );
    }

    #[test]
    fn carries_on_at_the_next_unit_after_staging_one() {
        let early = |unit: &str, line: &str| -> [String; 2] {
            [format!("1;s;{unit};{EARLY_ENCODED};file1"), line.to_owned()]
        };
        const EARLY_ENCODED: &str = "file1::fn::early%3B1";
        let before = [
            ("FILE file1", vec!["1;f;;;file1".to_owned()]),
            ("ENTITY early", early("", "1;e;3-4;3-4;file1").to_vec()),
            ("~ THREE", early("1", "1;e;3-3;3-3;file1").to_vec()),
            ("-three", early("1", "1;d;3;3;file1").to_vec()),
            ("+THREE", early("1", "1;a;3;;file1").to_vec()),
            ("~ FOUR", early("2", "1;e;4-4;4-4;file1").to_vec()),
            (
                "ENTITY late",
                vec![format!("1;s;;{LATE};file1"), "1;e;9-9;9-9;file1".into()],
            ),
            (
                "-nine",
                vec![format!("1;s;1;{LATE};file1"), "1;d;9;9;file1".into()],
            ),
            (
                "+NINE",
                vec![format!("1;s;1;{LATE};file1"), "1;a;9;;file1".into()],
            ),
        ];
        let rows = |rows: &[(&str, Vec<String>)]| {
            let rows: Vec<(&str, Vec<&str>)> = rows
                .iter()
                .map(|(text, payloads)| (*text, payloads.iter().map(String::as_str).collect()))
                .collect();
            let rows: Vec<(&str, &[&str])> = rows
                .iter()
                .map(|(text, payloads)| (*text, &payloads[..]))
                .collect();
            rows_with_records(&rows)
        };
        let mut app = entity_app_showing(vec![file(b" M", "file1")], rows(&before), |config| {
            config.gui.use_hunk_mode_in_diff_view = false;
        });
        key(&mut app, "0");
        let request = pending_request(&app);
        rendered(&mut app, &request, 0, rows(&before), true);
        assert_eq!(selected(&app, PaneId::Main), Some((2..5, UNIT)));
        assert_eq!(
            key(&mut app, "u"),
            stages(vec![file1_entity(DiffSide::Unstaged, EARLY, &[1])])
        );
        app.update(Message::Core(Event::Staged(Ok(Vec::new()))));
        let request = refresh(&mut app);
        let after = [
            before[0].clone(),
            ("ENTITY early", early("", "1;e;4-4;4-4;file1").to_vec()),
            before[5].clone(),
            before[6].clone(),
            before[7].clone(),
            before[8].clone(),
        ];
        rendered(&mut app, &request, 0, rows(&after), true);
        assert_eq!(
            selected(&app, PaneId::Main),
            Some((2..3, UNIT)),
            "~ FOUR, the next unit"
        );
    }

    #[test]
    fn stages_a_collapsed_entity_row_as_its_unit() {
        let rows = rows_with_records(&[
            ("a.ts · TypeScript · 1 entity", &["1;f;;;a.ts"]),
            ("", &[]),
            ("  ≈ t", &[]),
            ("", &[]),
            (
                "── a.ts › t L1–3 formatting only",
                &["1;s;1;a.ts::function::t;a.ts", "1;e;2-2;2-2;a.ts"],
            ),
        ]);
        let mut app = entity_app_showing(vec![file(b" M", "a.ts")], rows, |_| {});
        key(&mut app, "0");
        assert_eq!(selected(&app, PaneId::Main), Some((4..5, UNIT)));
        assert_eq!(
            key(&mut app, "<space>"),
            vec![Effect::Core(Command::Change(Change::StageEntities {
                renderer: 0,
                stagings: vec![EntityStaging {
                    file: PaneFile {
                        path: "a.ts".into(),
                        previous_path: None,
                        side: DiffSide::Unstaged,
                    },
                    entity: "a.ts::function::t".into(),
                    units: vec![1],
                }],
            }))]
        );
    }

    #[test]
    fn stages_a_file_summary_of_no_entity_by_its_lines() {
        let rows = rows_with_records(&[
            ("FILE file1", &["1;f;;;file1"]),
            ("", &[]),
            (
                "SUMMARY formatting only",
                &["1;e;6-6;6-6;file1", "1;e;9-9;9-9;file1"],
            ),
        ]);
        let mut app = entity_app_showing(vec![file(b" M", "file1")], rows, |_| {});
        key(&mut app, "0");
        assert_eq!(selected(&app, PaneId::Main), Some((2..3, HUNK)));
        let effects = key(&mut app, "<space>");
        let [Effect::Core(Command::Change(Change::Stage(files)))] = &effects[..] else {
            panic!("expected its lines staged, got {effects:?}");
        };
        let change = |line, deleted| ChangeLine { line, deleted };
        assert_eq!(
            files[0].lines,
            [
                change(6, false),
                change(6, true),
                change(9, false),
                change(9, true)
            ]
        );
    }

    #[test]
    fn sends_a_comment_on_the_selected_lines_to_an_agent() {
        let mut app = diff_app(|_| {});
        key(&mut app, "0");
        assert_eq!(key(&mut app, "t"), []);
        key(&mut app, "<ctrl+s>");
        assert_eq!(app.notice.as_deref(), Some("A comment needs some text"));
        type_text(&mut app, "why?");
        key(&mut app, "<enter>");
        type_text(&mut app, "really?");
        let effects = key(&mut app, "<ctrl+s>");
        let [
            Effect::Core(Command::Agent(AgentCommand::WriteComment {
                on: DiffSelection::Changes(files),
                text,
            })),
        ] = effects.as_slice()
        else {
            panic!("{effects:?}");
        };
        assert_eq!(text, "why?\nreally?");
        let [(file, lines)] = files.as_slice() else {
            panic!("{files:?}");
        };
        assert_eq!((file.side, lines.changes.len()), (DiffSide::Unstaged, 2));

        let comment = AgentComment {
            text: "why?".into(),
            workdir: "/repo".into(),
            of: "unstaged changes".into(),
            files: Vec::new(),
        };
        assert_eq!(
            app.update(Message::Core(Event::Agent(AgentEvent::CommentWritten(Ok(
                comment.clone()
            ))))),
            [Effect::Core(Command::Agent(AgentCommand::FindAgents))]
        );
        let agent = Agent {
            name: "fix the bug".into(),
            cwd: "/repo/src".into(),
            place: Place::Worktree,
            status: Some("busy".into()),
            via: Via::ClaudeInbox(7),
        };
        app.update(Message::Core(Event::Agent(AgentEvent::AgentsFound(
            Agents {
                in_repository: vec![agent.clone()],
                ..Agents::default()
            },
        ))));
        let send = key(&mut app, "<enter>");
        assert_eq!(
            send,
            [Effect::Core(Command::Agent(AgentCommand::SendComment {
                agent,
                comment: comment.clone()
            }))]
        );
        let failed = app.update(Message::Core(Event::Agent(AgentEvent::CommentSent {
            comment: comment.clone(),
            to: "fix the bug".into(),
            result: Err("gone".into()),
        })));
        assert!(
            failed.contains(&Effect::Core(Command::Agent(AgentCommand::FindAgents))),
            "offered again, not lost"
        );
        assert!(
            matches!(app.popups.shown(), Some(Popup::Alert { message, .. }) if message == "gone")
        );
    }

    fn agent_at(place: Place, name: &str, folder: &str, via: Via) -> Agent {
        Agent {
            name: name.into(),
            cwd: folder.into(),
            place,
            status: None,
            via,
        }
    }

    fn comment_why() -> AgentComment {
        AgentComment {
            text: "why?".into(),
            workdir: "/repo".into(),
            of: "unstaged changes".into(),
            files: Vec::new(),
        }
    }

    #[test]
    fn selects_no_agent_that_is_outside_the_repository() {
        let mut app = diff_app(|_| {});
        let other = agent_at(Place::Elsewhere, "other", "/other", Via::ClaudeInbox(8));
        let beside = agent_at(Place::Nearby, "beside", "/own/beside", Via::ClaudeInbox(7));
        let found = Agents {
            nearby: vec![beside],
            elsewhere: vec![other.clone()],
            problems: vec!["Couldn't look in tmux".into()],
            ..Agents::default()
        };
        app.find_agents(comment_why());
        app.update(Message::Core(Event::Agent(AgentEvent::AgentsFound(
            found.clone(),
        ))));
        assert_eq!(
            menu_labels(&app),
            [
                (Some('y'), "Copy to clipboard".into()),
                (None, "beside in beside".into()),
                (Some('o'), "Agents in other folders (1)…".into()),
            ]
        );
        assert_eq!(app.notice.as_deref(), Some("Couldn't look in tmux"));
        assert!(matches!(
            key(&mut app, "<enter>")[..],
            [Effect::Copy { .. }]
        ));

        app.find_agents(comment_why());
        app.update(Message::Core(Event::Agent(AgentEvent::AgentsFound(found))));
        assert_eq!(key(&mut app, "o"), []);
        assert_eq!(menu_labels(&app), [(None, "other in other".into())]);
        assert_eq!(
            key(&mut app, "<enter>"),
            [Effect::Core(Command::Agent(AgentCommand::SendComment {
                agent: other,
                comment: comment_why()
            }))]
        );
    }

    #[test]
    fn says_what_an_agent_is_doing_and_what_is_left_to_the_user() {
        let label = |agent| agent_item(agent, ELSEWHERE, comment_why()).label;
        let pasted = Via::Tmux { pane: "%1".into() };
        assert_eq!(
            label(agent_at(Place::Worktree, "agy", "/repo", pasted)),
            "agy (pasted, you press enter)"
        );
        let mut busy = agent_at(
            Place::OtherWorktree,
            &"long ".repeat(20),
            "/repo.fix",
            Via::ClaudeInbox(7),
        );
        busy.status = Some("busy".into());
        assert_eq!(
            label(busy),
            "long long long long long long long long… in repo.fix (busy)"
        );
    }

    #[test]
    fn keeps_a_comment_until_an_agent_has_it() {
        let mut app = diff_app(|_| {});
        let typed = |app: &App| text_box(app).input.text().to_owned();
        key(&mut app, "0");
        key(&mut app, "t");
        type_text(&mut app, "why?");
        key(&mut app, "<esc>");
        key(&mut app, "t");
        assert_eq!(typed(&app), "why?", "kept when the box is closed");
        key(&mut app, "<ctrl+s>");
        app.update(Message::Core(Event::Agent(AgentEvent::CommentWritten(
            Err("changed since".into()),
        ))));
        assert_eq!(text_box(&app).failed.as_deref(), Some("changed since"));
        assert_eq!(typed(&app), "why?", "kept when it can't be written");
        key(&mut app, "<esc>");
        key(&mut app, "<right>");
        key(&mut app, "t");
        assert_eq!(typed(&app), "why?", "kept for other lines");
        key(&mut app, "<ctrl+s>");
        app.update(Message::Core(Event::Agent(AgentEvent::CommentSent {
            comment: comment_why(),
            to: "other".into(),
            result: Ok(Delivery::Sent),
        })));
        key(&mut app, "t");
        assert_eq!(typed(&app), "", "not once it is sent");
    }

    #[test]
    fn commits_the_staged_files_with_the_message_typed() {
        let (mut app, _) = app_with(vec![file(b"A ", "myfile"), file(b"??", "other")]);
        assert_eq!(key(&mut app, "c"), []);
        type_text(&mut app, "my commit message q");
        assert_eq!(app.quit, None, "q is typed, not quitting");
        assert_eq!(
            key(&mut app, "<enter>"),
            [commit_effect("my commit message q", "", false)]
        );
        assert_eq!(app.popups.shown(), None);
        assert_eq!(
            app.update(Message::Core(Event::Committed {
                op: CommitOp::Commit {
                    summary: String::new(),
                    description: String::new(),
                    skip_hooks: false,
                },
                result: Ok(()),
            })),
            []
        );
        key(&mut app, "c");
        assert_eq!(
            commit_popup(&app).map(CommitMessage::message),
            Some((String::new(), String::new())),
            "a commit that succeeded leaves nothing to preserve"
        );
    }

    #[test]
    fn shows_the_selected_branchs_log() {
        let mut app = empty_app();
        app.update(Message::Core(Event::Refreshed(Ok(Box::new(Snapshot {
            branches: vec![branch("main", true), branch("feature", false)],
            remotes: vec![],
            ..empty_snapshot(vec![])
        })))));
        assert_eq!(
            log_render(&key(&mut app, "3")).as_deref(),
            Some("refs/heads/main")
        );
        assert_eq!(app.pane_title(PaneId::Main), "Log");
        assert_eq!(
            log_render(&key(&mut app, "j")).as_deref(),
            Some("refs/heads/feature")
        );
    }

    #[test]
    fn pages_and_jumps_through_menus() {
        let mut app = commits_panel(3);
        key(&mut app, "@");
        let selected = |app: &App| match app.popups.shown() {
            Some(Popup::Menu(menu)) => Some(menu.items.list.selected),
            _ => None,
        };
        for (down, up) in [(".", ","), (">", "<"), ("<end>", "<home>")] {
            key(&mut app, down);
            assert_eq!(selected(&app), Some(1), "{down}");
            key(&mut app, up);
            assert_eq!(selected(&app), Some(0), "{up}");
        }
        key(&mut app, ">");
        app.update(Message::Resize {
            width: 80,
            height: 3,
        });
        key(&mut app, ",");
        assert_eq!(selected(&app), Some(0), "up, with no room for the items");

        let mut app = consumers_app("consumers");
        key(&mut app, "0");
        let effects = key(&mut app, "i");
        find_consumers(&mut app, &effects);
        let last = consumers_popup(&app).map(|popup| popup.items().len() - 1);
        key(&mut app, ">");
        assert_eq!(consumers_popup(&app).map(|popup| popup.selected), last);
        key(&mut app, ",");
        assert_eq!(consumers_popup(&app).map(|popup| popup.selected), Some(0));
    }

    #[test]
    fn cycles_the_consumers_depth() {
        let mut app = consumers_app("consumers");
        key(&mut app, "0");
        let effects = key(&mut app, "i");
        find_consumers(&mut app, &effects);
        let mut depths = Vec::new();
        for _ in 0..3 {
            let effects = key(&mut app, "d");
            assert!(
                app.popups.shown().is_some(),
                "open until the next report comes"
            );
            depths.push(find_consumers(&mut app, &effects).depth);
            depths.push(consumers_popup(&app).map_or(9, |popup| popup.request.depth));
        }
        assert_eq!(depths, [2, 2, 0, 0, 1, 1]);
        assert_eq!(
            consumers_title(&app).as_deref(),
            Some("Consumers of Outer › early depth ≤ 1")
        );
        key(&mut app, "<esc>");
        assert_eq!(app.popups.shown(), None);
        assert!(app.main_focused, "escape closes the popup alone");
    }

    #[test]
    fn says_why_there_are_no_consumers_to_show() {
        let mut app = consumers_app("");
        key(&mut app, "0");
        assert_eq!(key(&mut app, "i"), []);
        assert_eq!(
            app.notice.as_deref(),
            Some("The diff renderer has no consumersCommand")
        );

        let mut app = consumers_app("consumers");
        key(&mut app, "0");
        let effects = key(&mut app, "i");
        let [Effect::Core(Command::FindConsumers(request))] = &effects[..] else {
            panic!("expected the consumers asked for, got {effects:?}");
        };
        app.update(Message::Core(Event::ConsumersFound {
            request: request.clone(),
            report: Err("The consumersCommand failed: no report for depth 7".into()),
        }));
        assert_eq!(
            app.notice.as_deref(),
            Some("The consumersCommand failed: no report for depth 7")
        );
        assert_eq!(app.popups.shown(), None);
        assert!(app.main_focused);
    }

    #[test]
    fn squashes_into_the_commit_below_once_confirmed() {
        let mut app = commits_panel(3);
        assert_eq!(key(&mut app, "s"), []);
        assert_eq!(confirm_title(&app), Some("Squash"));
        assert_eq!(
            key(&mut app, "<enter>"),
            [edit(&["c0"], TodoCommand::Squash, "")]
        );
        assert_eq!(shown_status(&app).as_deref(), Some("Squashing"));
        let op = RebaseOp::Edit {
            hashes: vec!["c0".into()],
            command: TodoCommand::Squash,
            flag: String::new(),
        };
        let effects = app.update(Message::Core(Event::Rebased { op, result: Ok(()) }));
        assert_eq!(effects, []);
        assert_eq!(shown_status(&app), None);
    }

    #[test]
    fn toggles_the_selected_lines_of_a_commits_file_and_marks_them() {
        let mut app = commit_files_app();
        let request = into_commit_file(&mut app, FILE1_DIFF);
        let effects = key(&mut app, "<space>");
        assert_eq!(patch_status(&app, "file1"), FileInPatch::Part);
        let narrower = render_into(&effects, PaneId::Main);
        assert_eq!(
            narrower.columns + layout::GUTTER_WIDTH,
            request.columns,
            "the diff makes room for the marks"
        );
        rendered(&mut app, &narrower, 0, text_rows(FILE1_DIFF), true);
        let marks = app.patch_marks(PaneId::Main, 0..9);
        assert_eq!(
            marks,
            Some(vec![
                false, false, false, false, false, false, true, true, false
            ]),
            "the hunk selected, -two and +TWO"
        );
    }
}

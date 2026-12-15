use std::collections::HashMap;
use std::fs::File;
use std::io::{Read as _, Seek as _, stdout};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use crate::keybindings::{self, Key};
use crate::{Config, Loaded};
use anyhow::{Context as _, Result};
use crossterm::event::{
    DisableBracketedPaste, DisableFocusChange, DisableMouseCapture, EnableBracketedPaste,
    EnableFocusChange, EnableMouseCapture, Event, EventStream, KeyCode, KeyEvent, KeyEventKind,
    KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use crossterm::execute;
use crossterm::style::Stylize as _;
use crossterm::terminal::EnterAlternateScreen;
use futures::StreamExt;
use poorgit_agents::{Agent, Comment, CommentedFile, Place, Via};
use poorgit_config::{self as config, AppState, Background};
use poorgit_diff::{CustomPatch, FileLines, Staging};
use poorgit_git::DiffSide;
use poorgit_git::bstr::{BStr, BString, ByteSlice};
use poorgit_git::command_log::Logged;
use poorgit_git::{
    ChangesInTheWay, Commands, DiscardLoss, Discards, Diverged, GitCommand, MergeVariant,
    Operation, OperationStep, PatchOp, PatchStep, Ran, Repo, StashKind, TodoChange, TodoCommand,
    TodoEdit, WouldLose, loses_more,
};
use poorgit_hosting::forge::{Fetched, Forges};
use poorgit_hosting::pull_request;
use poorgit_renderer::{
    Consumers, ConsumersValues, EntityPatchValues, Render, Update, Values, consumers_command,
    diff_options, entity_patch_command, run_consumers_command, run_entity_patch_command,
    speaks_osc1717,
};
use ratatui::DefaultTerminal;
use ratatui::layout::Size;
use ratatui::widgets::Clear;
use tokio::sync::mpsc::{self, UnboundedSender};
use tokio::time::{Instant, Interval, MissedTickBehavior};

use crate::app::{
    AmendTarget, App, BranchDeletion, BranchFailure, BranchOp, COMMIT_LIMIT, Checkout, CommentOn,
    DiffRequest, DiscardOp, Effect, EntityStaging, IntoBranch, LeftWorktrees, MergePlan, Message,
    Mouse, OfDiff, PaneFile, RebaseFailure, RebaseOp, RemoteOp, SelectedLines, Snapshot, Source,
    StashOp, SyncFailure, SyncOp, TagOp, Version, commit_status,
};
use crate::command_log;
use crate::commits::GraphedCommits;
use crate::consumers::ConsumersRequest;
use crate::images::Images;
use crate::pane::PaneId;
use crate::reviews;
use crate::view;

/// Runs poorgit on `repo`, remembering what outlasts it in the `state.yml` at `state_path`.
pub async fn run(repo: Repo, loaded: Loaded, state_path: Option<PathBuf>) -> Result<()> {
    let repo_name = repo_name(&repo);
    // Asked before the UI starts reading stdin, or the two race for the terminal's answer.
    let background = crate::theme::detect_background();
    let mut app = App::new(repo_name, loaded.config, background);
    let mut notices = Vec::new();
    if !loaded.unknown_keys.is_empty() {
        notices.push(format!(
            "config.yml has settings lazygit doesn't have either: {}",
            loaded.unknown_keys.join(", ")
        ));
    }
    let state = state_path
        .as_deref()
        .map_or(Ok(AppState::default()), AppState::load)
        .unwrap_or_else(|error| {
            notices.push(error_text(error));
            AppState::default()
        });
    let shown = app.command_log.shown() && !state.hide_command_log;
    app.command_log.set_shown(shown);
    app.notice = (!notices.is_empty()).then(|| notices.join("; "));
    let mouse = app.config.gui.mouse_events;
    let mut terminal = enter_terminal(mouse)?;
    let result = event_loop(&mut terminal, app, Arc::new(Mutex::new(repo)), state_path).await;
    let left = leave_terminal(mouse);
    result?;
    left
}

/// The working tree's directory name, as the status panel shows it.
fn repo_name(repo: &Repo) -> String {
    repo.workdir().file_name().map_or_else(
        || repo.workdir().display().to_string(),
        |name| name.to_string_lossy().into_owned(),
    )
}

/// Takes the terminal over: the alternate screen and raw mode, focus events, pasted text as a
/// whole rather than as keys, and the mouse if `mouse`.
fn enter_terminal(mouse: bool) -> Result<DefaultTerminal> {
    let terminal = ratatui::try_init().context("initialising the terminal")?;
    let entered = execute!(stdout(), EnableFocusChange, EnableBracketedPaste).and_then(|()| {
        if mouse {
            execute!(stdout(), EnableMouseCapture)
        } else {
            Ok(())
        }
    });
    if let Err(error) = entered {
        ratatui::restore();
        return Err(error).context("asking the terminal for focus and mouse events");
    }
    Ok(terminal)
}

/// Takes the terminal back after `leave_terminal`, keeping ratatui's terminal: making a new one
/// would ask the terminal where its cursor is, and the answer can be lost to the event reader
/// that was stopped for the editor.
fn resume_terminal(mouse: bool) -> Result<()> {
    crossterm::terminal::enable_raw_mode().context("putting the terminal back in raw mode")?;
    execute!(
        stdout(),
        EnterAlternateScreen,
        EnableFocusChange,
        EnableBracketedPaste
    )?;
    if mouse {
        execute!(stdout(), EnableMouseCapture)?;
    }
    Ok(())
}

/// Gives the terminal back as `enter_terminal` found it.
fn leave_terminal(mouse: bool) -> Result<()> {
    let left = execute!(stdout(), DisableFocusChange, DisableBracketedPaste).and_then(|()| {
        if mouse {
            execute!(stdout(), DisableMouseCapture)
        } else {
            Ok(())
        }
    });
    ratatui::restore();
    left.context("restoring the terminal's focus and mouse events")
}

/// Gives the terminal to `run` until it finishes, taking it back as it was, with a new reader of
/// its events since the old one is stopped so as not to take `run`'s input.
async fn suspended<T>(
    events: EventStream,
    mouse: bool,
    run: impl Future<Output = T>,
) -> Result<(EventStream, T)> {
    drop(events);
    leave_terminal(mouse)?;
    let result = run.await;
    resume_terminal(mouse)?;
    Ok((EventStream::new(), result))
}

fn start(app: &mut App, size: Size) -> Vec<Effect> {
    let mut effects = app.update(Message::Resize {
        width: size.width,
        height: size.height,
    });
    effects.extend(app.start());
    effects
}

async fn event_loop(
    terminal: &mut DefaultTerminal,
    mut app: App,
    repo: Arc<Mutex<Repo>>,
    state_path: Option<PathBuf>,
) -> Result<()> {
    let (channel, mut receiver) = mpsc::unbounded_channel();
    let sender = Sender { channel, repo: 0 };
    poorgit_git::command_log::set({
        let sender = sender.clone();
        move |logged| send(&sender, Message::CommandLogged(logged))
    });
    // As lazygit's `getRandomTip`, a different one each time.
    let seed = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.subsec_nanos().into());
    app.add_random_tip(seed);
    let mut runner = Runner::new(
        repo,
        sender,
        &app.config,
        app.forges.clone(),
        app.background,
        state_path,
    );
    let mut events = EventStream::new();
    let refresher = &app.config.refresher;
    let mut refresh = (app.config.git.auto_refresh && refresher.refresh_interval > 0).then(|| {
        let period = Duration::from_secs(refresher.refresh_interval);
        let mut interval = tokio::time::interval_at(Instant::now() + period, period);
        interval.set_missed_tick_behavior(MissedTickBehavior::Skip);
        interval
    });
    let mut fetch = (app.config.git.auto_fetch && refresher.fetch_interval > 0)
        .then(|| FetchTimer::new(Duration::from_secs(refresher.fetch_interval)));
    let mut spinner = tokio::time::interval(view::SPINNER_RATE);
    spinner.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let mut effects = start(&mut app, terminal.size()?);
    let mouse_events = app.config.gui.mouse_events;
    let prompt_to_return = app.config.prompt_to_return_from_subprocess;
    // Events that change nothing, such as the pointer moving, draw no frame.
    let mut redraw = true;
    let mut images = Images::default();
    loop {
        let mut resumed = false;
        // A repository opened in place of this one starts as poorgit does.
        let mut opened_effects = Vec::new();
        for effect in effects.drain(..) {
            match effect {
                Effect::RunEditor(command) => {
                    let result;
                    (events, result) =
                        suspended(events, mouse_events, run_in_terminal(command)).await?;
                    if let Err(error) = result {
                        app.notice = Some(error_text(error));
                    }
                    resumed = true;
                    runner.run(Effect::Refresh);
                }
                Effect::OpenRepo {
                    path,
                    return_here,
                    open_on,
                } => match Repo::open(&path) {
                    Ok(opened) => {
                        let mut parents = app.parent_repos.clone();
                        if return_here {
                            parents.push(runner.commands.workdir().to_owned());
                        }
                        runner.run(Effect::StopRender(PaneId::Main));
                        runner.run(Effect::StopRender(PaneId::Secondary));
                        runner.limit_commits = true;
                        let name = repo_name(&opened);
                        runner.commands = opened.commands();
                        *lock(&runner.repo) = opened;
                        if let Some(fetch) = &mut fetch {
                            fetch.opened(runner.commands.workdir());
                        }
                        runner.sender = runner.sender.next();
                        app = App::new(name, app.config.clone(), app.background);
                        app.parent_repos = parents;
                        if let Some(tab) = open_on {
                            app.open_on(tab);
                        }
                        opened_effects = start(&mut app, terminal.size()?);
                    }
                    Err(error) => app.notice = Some(error_text(error)),
                },
                Effect::Commit { .. }
                | Effect::Amend
                | Effect::CommitInEditor
                | Effect::RewordHeadInEditor
                | Effect::RewordInEditor { .. }
                | Effect::MergeTool => match runner.commit_command(&effect) {
                    Ok((command, true)) => {
                        let status = commit_status(&effect);
                        let result;
                        (events, result) = suspended(
                            events,
                            mouse_events,
                            runner.commit_in_terminal(command, prompt_to_return),
                        )
                        .await?;
                        resumed = true;
                        send(&runner.sender, Message::Committed { status, result });
                    }
                    Ok((command, false)) => {
                        let hook = match &effect {
                            Effect::Commit {
                                skip_hooks: true, ..
                            } => None,
                            _ => Some("pre-commit"),
                        };
                        runner.commit_in_background(command, commit_status(&effect), hook);
                    }
                    Err(error) => {
                        let status = commit_status(&effect);
                        let result = Err(error_text(error));
                        send(&runner.sender, Message::Committed { status, result });
                    }
                },
                // As lazygit's `WithGpgHandling`: a reword git signs needs the terminal for the
                // passphrase, as a commit does.
                Effect::Rebase {
                    op:
                        RebaseOp::RewordHead {
                            hash,
                            summary,
                            description,
                        },
                    ..
                } => {
                    let in_terminal = {
                        let repo = lock(&runner.repo);
                        signs_in_terminal(&runner.git, || repo.signs_commits()).map(|signs| {
                            signs.then(|| repo.reword_head_command(&summary, &description))
                        })
                    };
                    let op = RebaseOp::RewordHead {
                        hash,
                        summary,
                        description,
                    };
                    match in_terminal {
                        Ok(Some(command)) => {
                            let action = command_log::rebase_action(&op);
                            send(&runner.sender, Message::ActionStarted(action));
                            let result;
                            (events, result) = suspended(
                                events,
                                mouse_events,
                                runner.commit_in_terminal(command, prompt_to_return),
                            )
                            .await?;
                            resumed = true;
                            let result = result.map_err(RebaseFailure::Failed);
                            send(&runner.sender, Message::Rebased { op, result });
                        }
                        Ok(None) => runner.run(Effect::Rebase {
                            op,
                            accepted: Vec::new(),
                        }),
                        Err(error) => {
                            let result = Err(error.into());
                            send(&runner.sender, Message::Rebased { op, result });
                        }
                    }
                }
                // As lazygit's `WithGpgHandling`: a tag git signs needs the terminal for the
                // passphrase, as a commit does.
                Effect::Tag(TagOp::Create { name, at, message }) => {
                    let in_terminal = {
                        let repo = lock(&runner.repo);
                        signs_in_terminal(&runner.git, || repo.signs_tags()).map(|signs| {
                            signs.then(|| repo.create_tag_command(&name, at.as_deref(), &message))
                        })
                    };
                    let op = TagOp::Create { name, at, message };
                    match in_terminal {
                        Ok(Some(command)) => {
                            let result;
                            (events, result) = suspended(
                                events,
                                mouse_events,
                                runner.commit_in_terminal(command, prompt_to_return),
                            )
                            .await?;
                            resumed = true;
                            send(&runner.sender, Message::TagDone { op, result });
                        }
                        Ok(None) => runner.run(Effect::Tag(op)),
                        Err(error) => {
                            let result = Err(error_text(error));
                            send(&runner.sender, Message::TagDone { op, result });
                        }
                    }
                }
                effect => runner.run(effect),
            }
        }
        if resumed {
            // What ran left its own screen behind. A blank frame repaints every cell, where
            // `Terminal::clear` would ask the terminal where its cursor is and can miss the answer.
            terminal.draw(|frame| frame.render_widget(Clear, frame.area()))?;
            // It may have cleared the images too, so they are sent again.
            images.free_others(&mut stdout(), [])?;
        }
        if app.quit {
            images.free_others(&mut stdout(), [])?;
            return Ok(());
        }
        if !opened_effects.is_empty() {
            effects = opened_effects;
            continue;
        }
        if redraw || resumed {
            images.send(&mut stdout(), app.shown_images())?;
            terminal.draw(|frame| view::draw(frame, &app))?;
            // Only once nothing on screen shows them, so that none is seen to go.
            images.free_others(&mut stdout(), app.shown_images())?;
            redraw = false;
        }
        let message = tokio::select! {
            event = events.next() => match event {
                Some(Ok(Event::Key(event))) if event.kind == KeyEventKind::Press => match key(&event) {
                    Some(key) => Message::Key(key),
                    None => continue,
                },
                Some(Ok(Event::Resize(width, height))) => Message::Resize { width, height },
                Some(Ok(Event::FocusGained)) => Message::Refresh,
                Some(Ok(Event::Paste(text))) => Message::Paste(text),
                Some(Ok(Event::Mouse(event))) => match mouse(&event) {
                    Some(kind) => Message::Mouse { kind, column: event.column, row: event.row },
                    None => continue,
                },
                Some(Ok(_)) => continue,
                Some(Err(error)) => return Err(error).context("reading terminal events"),
                None => return Ok(()),
            },
            Some((repo, message)) = receiver.recv() => {
                if repo != runner.sender.repo && !matches!(message, Message::CommandLogged(_)) {
                    continue;
                }
                message
            }
            Some(_) = async { Some(refresh.as_mut()?.tick().await) } => Message::Refresh,
            // Only to draw the spinner's next frame.
            _ = spinner.tick(), if app.statuses.waiting() => {
                redraw = true;
                continue;
            }
            Some(_) = async { Some(fetch.as_mut()?.tick(runner.commands.workdir()).await) } => {
                runner.fetch_in_background();
                continue;
            }
        };
        effects = app.update(message);
        redraw = true;
        // What else has arrived meanwhile, such as the rest of a render being read, is handled
        // before the next frame is drawn, rather than drawing a frame for each.
        while let Ok((repo, message)) = receiver.try_recv() {
            // The command log is of the session, whichever repository ran the command.
            if repo == runner.sender.repo || matches!(message, Message::CommandLogged(_)) {
                effects.extend(app.update(message));
            }
        }
    }
}

/// When to fetch in the background: at startup, then at an interval, as lazygit's
/// `startBackgroundFetch`.
struct FetchTimer {
    interval: Interval,
    /// When each repository was last fetched, by its working tree.
    fetched: HashMap<PathBuf, Instant>,
}

impl FetchTimer {
    fn new(period: Duration) -> Self {
        let mut interval = tokio::time::interval(period);
        interval.set_missed_tick_behavior(MissedTickBehavior::Skip);
        Self {
            interval,
            fetched: HashMap::new(),
        }
    }

    /// Waits until the repository at `workdir`, the one open, is to be fetched, giving the time.
    async fn tick(&mut self, workdir: &Path) -> Instant {
        self.interval.tick().await;
        let now = Instant::now();
        self.fetched.insert(workdir.to_owned(), now);
        now
    }

    /// Has the repository at `workdir`, just opened in place of another, fetched at once, unless
    /// it was within the interval, as lazygit's `onSwitchToNewRepo`.
    fn opened(&mut self, workdir: &Path) {
        let fetched = self.fetched.get(workdir);
        if fetched.is_none_or(|fetched| fetched.elapsed() > self.interval.period()) {
            self.interval.reset_immediately();
        }
    }
}

/// How long a popup that wasn't expected is shown before it takes keys.
const TIME_TO_READ: Duration = Duration::from_millis(500);

/// lazygit's wait before a render says it is loading.
const LOADING_DELAY: Duration = Duration::from_millis(200);

/// What effects run against.
struct Runner {
    repo: Arc<Mutex<Repo>>,
    /// The repository's commands, to make without waiting for it while it is busy, as it is
    /// through a refresh or a commit's hooks.
    commands: Commands,
    sender: Sender,
    /// The git settings, which the diff's context and whitespace toggles change as it runs.
    git: Arc<config::Git>,
    os: Arc<config::Os>,
    /// `agents`.
    agents: Arc<[config::AgentCommand]>,
    background: Background,
    /// `gui.tabWidth`, for the renders.
    tab_width: u16,
    /// `gui.wrapLinesInDiffView`.
    wrap_diffs: bool,
    renders: Arc<Mutex<Renders>>,
    /// Whether a refresh reads only the first commits.
    limit_commits: bool,
    /// Where the answer to what a fetch, pull or push asked for goes.
    credential_answer: Arc<Mutex<Option<std::sync::mpsc::Sender<String>>>>,
    /// Held while a comment or review is sent: GitHub allows one pending review, which two
    /// comments sent at once would both try to start.
    reviewing: Arc<Mutex<()>>,
    forges: Forges,
    /// `state.yml`, or `None` to remember nothing.
    state_path: Option<PathBuf>,
}

/// The render each pane is reading.
#[derive(Default)]
struct Renders {
    main: RenderSlot,
    secondary: RenderSlot,
}

impl Renders {
    fn slot(&mut self, pane: PaneId) -> &mut RenderSlot {
        match pane {
            PaneId::Main => &mut self.main,
            PaneId::Secondary => &mut self.secondary,
        }
    }
}

/// A pane's render. One that finishes starting after a newer one was asked for is stopped rather
/// than kept.
#[derive(Default)]
struct RenderSlot {
    generation: u64,
    current: Option<Render>,
}

impl Runner {
    fn new(
        repo: Arc<Mutex<Repo>>,
        sender: Sender,
        config: &Config,
        forges: Forges,
        background: Background,
        state_path: Option<PathBuf>,
    ) -> Self {
        let commands = lock(&repo).commands();
        Self {
            repo,
            commands,
            sender,
            git: Arc::new(config.git.clone()),
            os: Arc::new(config.os.clone()),
            agents: config.agents.clone().into(),
            background,
            tab_width: config.gui.tab_width,
            wrap_diffs: config.gui.wrap_lines_in_diff_view,
            renders: Arc::default(),
            limit_commits: true,
            credential_answer: Arc::default(),
            reviewing: Arc::default(),
            forges,
            state_path,
        }
    }

    /// Runs `job` on a blocking thread with the repository locked, and sends the message it
    /// gives once the lock is released.
    fn with_repo(&self, job: impl FnOnce(&Repo, &config::Git) -> Message + Send + 'static) {
        let repo = self.repo.clone();
        let sender = self.sender.clone();
        let git = self.git.clone();
        tokio::task::spawn_blocking(move || {
            let message = job(&lock(&repo), &git);
            send(&sender, message);
        });
    }

    /// Asks the user for a credential in a popup, and waits for the answer, or for nothing if
    /// another command asks meanwhile or poorgit quits.
    fn ask_for_credentials(
        &self,
    ) -> impl FnMut(poorgit_git::Credential) -> Option<String> + Send + 'static {
        // Weak, for quitting to drop the sender of an answer that will never come.
        let answers = Arc::downgrade(&self.credential_answer);
        let sender = self.sender.clone();
        move |credential| {
            let (answer, answered) = std::sync::mpsc::channel();
            *lock(&*answers.upgrade()?) = Some(answer);
            send(&sender, Message::CredentialRequested(credential));
            answered.recv().ok()
        }
    }

    fn send_after(&self, delay: Duration, message: Message) {
        let sender = self.sender.clone();
        tokio::spawn(async move {
            tokio::time::sleep(delay).await;
            send(&sender, message);
        });
    }

    fn run(&mut self, effect: Effect) {
        match effect {
            Effect::Refresh => {
                let repo = self.repo.clone();
                let sender = self.sender.clone();
                let git = self.git.clone();
                let commit_limit = self.limit_commits.then_some(COMMIT_LIMIT);
                tokio::task::spawn_blocking(move || {
                    let snapshot = read_snapshot(&repo, &git, commit_limit).map_err(error_text);
                    send(&sender, Message::Refreshed(snapshot));
                });
            }
            Effect::Sync(op) => {
                let repo = self.repo.clone();
                let sender = self.sender.clone();
                let ask = self.ask_for_credentials();
                let fetch_all = self.git.fetch_all;
                tokio::task::spawn_blocking(move || {
                    let hooked = match op {
                        SyncOp::Push { .. }
                        | SyncOp::PushTag { .. }
                        | SyncOp::DeleteRemoteBranches(_)
                        | SyncOp::DeleteBranches(_) => has_hook(&sender, &lock(&repo), "pre-push"),
                        SyncOp::Fetch
                        | SyncOp::FetchRemote(_)
                        | SyncOp::Pull { .. }
                        | SyncOp::FastForward(_) => false,
                    };
                    let result = showing_hook(&sender, hooked, || sync(&repo, &op, fetch_all, ask));
                    send(&sender, Message::Synced { op, result });
                });
            }
            Effect::DiffOptions {
                context,
                ignore_whitespace,
            } => {
                let git = Arc::make_mut(&mut self.git);
                git.diff_context_size = context;
                git.ignore_whitespace_in_diff_view = ignore_whitespace;
            }
            Effect::Autoscroll(tick) => {
                self.send_after(tick.after, Message::Autoscroll(tick.generation))
            }
            Effect::ExpireStatus { id, after } => {
                self.send_after(after, Message::StatusExpired(id))
            }
            Effect::GiveTimeToRead(popup) => {
                self.send_after(TIME_TO_READ, Message::PopupRead(popup))
            }
            Effect::AnswerCredential(answer) => {
                if let Some(answers) = lock(&self.credential_answer).take()
                    && answers.send(answer).is_err()
                {
                    // The fetch, pull or push that asked has stopped already, and its result
                    // says why.
                }
            }
            Effect::AddWorktree { path, base, branch } => self.with_repo(move |repo, _| {
                let result = repo
                    .add_worktree(&path, &base, branch.as_deref())
                    .map_err(error_text);
                Message::WorktreeAdded { path, result }
            }),
            Effect::Undo { step, redo } => self.with_repo(move |repo, _| {
                let result = repo.take_undo_step(&step, redo).map_err(error_text);
                Message::Undone { redo, result }
            }),
            Effect::Remote(op) => self.with_repo(move |repo, _| {
                let result = match &op {
                    RemoteOp::Add { name, url } => repo.add_remote(name, url),
                    RemoteOp::Edit {
                        name,
                        new_name,
                        url,
                    } => repo.edit_remote(name, new_name, url),
                    RemoteOp::Remove(name) => repo.remove_remote(name),
                }
                .map_err(error_text);
                Message::RemoteDone { op, result }
            }),
            Effect::LoadBranchCommits { of, limit, reload } => self.with_repo(move |repo, git| {
                let result = repo
                    .refs()
                    .and_then(|refs| {
                        let read = |reference, hidden| {
                            let mains = &git.main_branches;
                            let limit = limit.unwrap_or(usize::MAX);
                            repo.ref_commits(&refs, reference, hidden, limit, mains)
                        };
                        Ok(match &of.diverged_from {
                            None => read(&of.reference, None)?.into(),
                            // Read apart, for neither side to crowd out the other.
                            Some(other) => GraphedCommits::diverged(
                                read(other, Some(&of.reference))?,
                                read(&of.reference, Some(other))?,
                            ),
                        })
                    })
                    .map_err(error_text);
                Message::BranchCommitsLoaded {
                    of,
                    limit,
                    reload,
                    result,
                }
            }),
            Effect::Discard { op, accepted } => {
                let sender = self.sender.clone();
                self.with_repo(move |repo, git| {
                    let started = || {
                        let action = command_log::discard_action(&op);
                        send(&sender, Message::ActionStarted(action));
                    };
                    let result = discard(repo, git, &op, &accepted, started).map_err(error_text);
                    Message::Discarded { op, result }
                });
            }
            Effect::CheckMarkedBase(hash) => self.with_repo(move |repo, _| {
                let in_branch = repo.is_in_head(&hash).map_err(error_text);
                Message::MarkedBaseChecked {
                    in_branch: in_branch.map(|in_branch| in_branch == Some(true)),
                    hash,
                }
            }),
            Effect::PlanMerge(branch) => self.with_repo(move |repo, git| {
                let plan = repo
                    .can_fast_forward_to(&branch)
                    .map(|can_fast_forward| MergePlan {
                        can_fast_forward,
                        preference: repo.fast_forward_preference(&git.merging.args),
                    })
                    .map_err(error_text);
                Message::MergePlanned { branch, plan }
            }),
            Effect::PlanRebase { branch, name } => self.with_repo(move |repo, git| {
                let base_branch = repo
                    .refs()
                    .and_then(|refs| refs.ensure_has(&branch))
                    .and_then(|()| repo.base_branch("HEAD", &git.main_branches))
                    .map_err(error_text);
                Message::RebasePlanned {
                    branch,
                    name,
                    base_branch,
                }
            }),
            Effect::PlanUpstreamOptions(branch) => self.with_repo(move |repo, git| {
                let base_branch = repo
                    .base_branch(&format!("refs/heads/{branch}"), &git.main_branches)
                    .map_err(error_text);
                Message::UpstreamOptionsPlanned {
                    branch,
                    base_branch,
                }
            }),
            Effect::Tag(op) => self.with_repo(move |repo, _| {
                let result = match &op {
                    TagOp::Create { name, at, message } => {
                        repo.create_tag_command(name, at.as_deref(), message).run()
                    }
                    TagOp::Delete(name) => repo.delete_tag(name),
                };
                let result = result.map_err(error_text);
                Message::TagDone { op, result }
            }),
            Effect::Stash { op, accepted } => {
                let sender = self.sender.clone();
                self.with_repo(move |repo, _| {
                    let started = || {
                        let action = command_log::stash_action(&op);
                        send(&sender, Message::ActionStarted(action));
                    };
                    let result = change_stash(repo, &op, &accepted, started).map_err(error_text);
                    Message::StashDone { op, result }
                });
            }
            Effect::Rebase { op, accepted } => {
                let sender = self.sender.clone();
                self.with_repo(move |repo, git| {
                    let started = || {
                        let action = command_log::rebase_action(&op);
                        send(&sender, Message::ActionStarted(action));
                    };
                    let result = rebase(repo, git, &op, &accepted, started);
                    Message::Rebased { op, result }
                });
            }
            Effect::Branch(op) => self.with_repo(move |repo, _| {
                let result = change_branches(repo, &op);
                Message::BranchDone { op, result }
            }),
            Effect::Checkout(Checkout {
                op,
                stashes,
                accepted,
            }) => self.with_repo(move |repo, _| {
                let target = match &op {
                    BranchOp::Checkout(name)
                    | BranchOp::CheckoutRemote(name)
                    | BranchOp::Create { name, .. } => name,
                    _ => "the previous branch",
                };
                let result = if stashes {
                    // lazygit's `AutoStashForCheckout`.
                    let message = format!("Auto-stashing changes for checking out {target}");
                    repo.with_auto_stash(&message, || checkout(repo, &op, &accepted))
                } else {
                    checkout(repo, &op, &accepted)
                };
                let result = result.map_err(|error| branch_failure(error, accepted));
                Message::BranchDone { op, result }
            }),
            Effect::LoadConflicts(path) => {
                let workdir = self.commands.workdir().to_owned();
                let sender = self.sender.clone();
                tokio::task::spawn_blocking(move || {
                    let result = std::fs::read(workdir.join(&path))
                        .map(|content| String::from_utf8_lossy(&content).into_owned())
                        .map_err(|error| format!("couldn't read {path}: {error}"));
                    send(&sender, Message::ConflictsLoaded { path, result });
                });
            }
            Effect::WriteFile { path, content } => {
                let workdir = self.commands.workdir().to_owned();
                let sender = self.sender.clone();
                tokio::task::spawn_blocking(move || {
                    if let Err(error) = std::fs::write(workdir.join(&path), content) {
                        send(
                            &sender,
                            Message::Notice(format!("couldn't write {path}: {error}")),
                        );
                    }
                    send(&sender, Message::Refresh);
                });
            }
            Effect::MergeFile { path, strategy } => self.with_repo(move |repo, _| {
                let merged = repo.merge_file(path.as_bytes().as_bstr(), strategy);
                Message::Staged(merged.map(|()| Vec::new()).map_err(error_text))
            }),
            Effect::ResolveConflict { path, resolution } => self.with_repo(move |repo, _| {
                let resolved = repo.resolve_whole(path.as_bstr(), resolution);
                Message::Staged(resolved.map(|()| Vec::new()).map_err(error_text))
            }),
            Effect::LoadCommitMessage { hash, then } => self.with_repo(move |repo, _| {
                let result = repo.commit_message(&hash).map_err(error_text);
                Message::CommitMessageLoaded { hash, then, result }
            }),
            Effect::LoadCommitFiles {
                panel,
                hash,
                reload,
            } => self.with_repo(move |repo, git| {
                let result = repo
                    .commit_files(&hash, git.rename_similarity_threshold)
                    .map_err(error_text);
                Message::CommitFilesLoaded {
                    panel,
                    hash,
                    reload,
                    result,
                }
            }),
            Effect::LoadAllCommits => {
                self.limit_commits = false;
                self.run(Effect::Refresh);
            }
            Effect::Render {
                pane,
                request,
                rows_wanted,
            } => {
                let generation = {
                    let mut renders = lock(&self.renders);
                    let slot = renders.slot(pane);
                    slot.generation += 1;
                    slot.current = None;
                    slot.generation
                };
                let slow = Message::RenderSlow {
                    pane,
                    request: request.clone(),
                };
                self.send_after(LOADING_DELAY, slow);
                let commands = self.commands.clone();
                let sender = self.sender.clone();
                let git = self.git.clone();
                let values = Values {
                    width: request.columns,
                    height: request.rows,
                    tab_width: self.tab_width,
                    wrap: request.wraps(self.wrap_diffs),
                    background: self.background,
                    diff_context: git.diff_context_size,
                };
                let renders = self.renders.clone();
                tokio::task::spawn_blocking(move || {
                    match start_render(
                        pane,
                        &commands,
                        &git,
                        &values,
                        &request,
                        rows_wanted,
                        &sender,
                    ) {
                        Ok(render) => {
                            let mut renders = lock(&renders);
                            let slot = renders.slot(pane);
                            if slot.generation == generation {
                                slot.current = Some(render);
                            }
                        }
                        Err(error) => {
                            let update = Err(error_text(error));
                            send(
                                &sender,
                                Message::Rendered {
                                    pane,
                                    request,
                                    update,
                                },
                            );
                        }
                    }
                });
            }
            Effect::ReadRender { pane, rows } => {
                if let Some(render) = &lock(&self.renders).slot(pane).current {
                    render.read_until(rows);
                }
            }
            Effect::StopRender(pane) => {
                let mut renders = lock(&self.renders);
                let slot = renders.slot(pane);
                slot.generation += 1;
                slot.current = None;
            }
            Effect::Stage(files) => self.with_repo(move |repo, git| {
                let staged = stage(repo, git, &files).map(|()| Vec::new());
                Message::Staged(staged.map_err(error_text))
            }),
            Effect::StageEntities { renderer, stagings } => self.with_repo(move |repo, git| {
                let staged = stage_entities(repo, git, renderer, &stagings);
                Message::Staged(staged.map_err(error_text))
            }),
            Effect::ToggleStaged(shown) => {
                let sender = self.sender.clone();
                self.with_repo(move |repo, git| {
                    let toggle = || -> Result<()> {
                        let files = repo.changes_to(&shown, git.rename_similarity_threshold)?;
                        let stageable = repo.stageable(&files)?;
                        if stageable.is_empty() {
                            send(&sender, Message::ActionStarted("Unstage file"));
                            repo.unstage_files(&files)
                        } else {
                            send(&sender, Message::ActionStarted("Stage file"));
                            repo.stage_files(&stageable)
                        }
                    };
                    Message::Staged(toggle().map(|()| Vec::new()).map_err(error_text))
                })
            }
            Effect::StageAll(then) => self.with_repo(move |repo, _| {
                let result = repo.stage_all().map_err(error_text);
                Message::StagedAll { then, result }
            }),
            Effect::FindUnstaged(operation) => self.with_repo(move |repo, _| {
                let result = repo.unstaged_files().map_err(error_text);
                Message::UnstagedFound { operation, result }
            }),
            Effect::Edit { paths, line, diff } => {
                let commands = self.commands.clone();
                let os = self.os.clone();
                let sender = self.sender.clone();
                tokio::task::spawn_blocking(move || {
                    match edit_command(&commands, &os, &paths, line, diff.as_ref()) {
                        Ok(command) if command.suspend => {
                            send(&sender, Message::EditorFound(command.command));
                        }
                        Ok(command) => run_in_background(&sender, command.command),
                        Err(error) => send(&sender, Message::Notice(error_text(error))),
                    }
                });
            }
            Effect::OpenFile { path, diff } => {
                match paths_to_open(self.commands.workdir(), &[path], diff.as_ref()) {
                    Ok(paths) => {
                        for path in paths {
                            run_in_background(&self.sender, self.os.open(&path));
                        }
                    }
                    Err(error) => send(&self.sender, Message::Notice(error_text(error))),
                }
            }
            Effect::OpenLink(link) => run_in_background(&self.sender, self.os.open_link(&link)),
            Effect::CopyPatch(patch) => {
                let os = self.os.clone();
                self.with_repo(move |repo, git| {
                    let result = custom_patch_diffs(repo, git, &patch)
                        .and_then(|diffs| custom_patch_text(&patch, &diffs, false))
                        .and_then(|text| copy_to_clipboard(&os, &text))
                        .map_err(error_text);
                    Message::Copied {
                        what: "Patch",
                        result,
                    }
                });
            }
            Effect::WriteComment { on, text } => self.with_repo(move |repo, git| {
                Message::CommentWritten(write_comment(repo, git, &on, text).map_err(error_text))
            }),
            Effect::FindAgents { comment, worktrees } => {
                let commands = self.agents.clone();
                let sender = self.sender.clone();
                spawn_detached(move || {
                    let mut found = poorgit_agents::find(&comment.workdir, &worktrees);
                    found.agents.extend(commands.iter().map(|agent| Agent {
                        name: agent.name.clone(),
                        cwd: comment.workdir.clone(),
                        place: Place::Worktree,
                        status: None,
                        via: Via::Command(agent.command.clone()),
                    }));
                    found.agents.sort_by_key(|agent| agent.place);
                    send(&sender, Message::AgentsFound { comment, found });
                });
            }
            Effect::SendComment { agent, comment } => {
                let sender = self.sender.clone();
                tokio::task::spawn_blocking(move || {
                    let result = poorgit_agents::send(&agent, &comment).map_err(error_text);
                    let to = agent.name;
                    send(
                        &sender,
                        Message::CommentSent {
                            comment,
                            to,
                            result,
                        },
                    );
                });
            }
            Effect::Copy { text, what } => {
                let os = self.os.clone();
                let sender = self.sender.clone();
                tokio::task::spawn_blocking(move || {
                    let result = copy_to_clipboard(&os, &text).map_err(error_text);
                    send(&sender, Message::Copied { what, result });
                });
            }
            Effect::RememberCommandLog { hidden } => {
                let Some(path) = self.state_path.clone() else {
                    return;
                };
                let sender = self.sender.clone();
                tokio::task::spawn_blocking(move || {
                    let updated = AppState::update(&path, |state| state.hide_command_log = hidden);
                    if let Err(error) = updated {
                        send(&sender, Message::Notice(error_text(error)));
                    }
                });
            }
            Effect::LoadCachedPullRequests => {
                let workdir = self.commands.workdir().to_owned();
                let sender = self.sender.clone();
                tokio::task::spawn_blocking(move || {
                    let cached = pull_request::Cache::new()
                        .map_or(Ok(Vec::new()), |cache| cache.load(&workdir))
                        .map_err(error_text);
                    send(&sender, Message::PullRequestsCached(cached));
                });
            }
            Effect::FetchPullRequests(fetch) => {
                let repo = self.repo.clone();
                let workdir = self.commands.workdir().to_owned();
                let sender = self.sender.clone();
                let forges = self.forges.clone();
                spawn_detached(move || {
                    let fetched = forges.fetch_from_base(
                        fetch.remotes,
                        || lock(&repo).github_base_remote(),
                        |forge, base| forge.pull_requests(&base.repo, &fetch.branches),
                    );
                    let cached = match &fetched {
                        Ok(Fetched::Found(pull_requests)) => pull_request::Cache::new()
                            .map_or(Ok(()), |cache| cache.save(&workdir, pull_requests)),
                        _ => Ok(()),
                    };
                    send(
                        &sender,
                        Message::PullRequestsFetched(fetched.map_err(error_text)),
                    );
                    if let Err(error) = cached {
                        let error = format!("Error caching pull requests: {error:#}");
                        send(&sender, Message::CommandLogged(Logged::Command(error)));
                    }
                });
            }
            Effect::LoadReviews(remotes) => {
                let repo = self.repo.clone();
                let sender = self.sender.clone();
                let forges = self.forges.clone();
                spawn_detached(move || {
                    let loaded = forges.fetch_from_base(
                        remotes,
                        || lock(&repo).github_base_remote(),
                        |forge, base| {
                            Ok(reviews::Loaded {
                                remote: base.name.clone(),
                                pull_requests: forge.reviewable(&base.repo)?,
                            })
                        },
                    );
                    send(&sender, Message::ReviewsLoaded(loaded.map_err(error_text)));
                });
            }
            Effect::FetchReviewCommits(commits) => {
                let commands = self.commands.clone();
                let ask = self.ask_for_credentials();
                let sender = self.sender.clone();
                spawn_detached(move || {
                    let reviews::Commits { remote, base, head } = &commits;
                    let merge_base = commands
                        .fetch_merge_base(remote, base, head, ask)
                        .map_err(error_text);
                    let fetched = Message::ReviewCommitsFetched {
                        commits,
                        merge_base,
                    };
                    send(&sender, fetched);
                });
            }
            Effect::LoadReviewThreads(pull_request) => {
                let sender = self.sender.clone();
                let forges = self.forges.clone();
                spawn_detached(move || {
                    let threads = forges
                        .for_repo(&pull_request.repo)
                        .and_then(|forge| forge.threads(&pull_request))
                        .map_err(error_text);
                    let id = pull_request.id;
                    send(&sender, Message::ReviewThreadsLoaded { id, threads });
                });
            }
            Effect::DeleteComment { pull_request, id } => {
                let reviewing = self.reviewing.clone();
                let sender = self.sender.clone();
                let forges = self.forges.clone();
                tokio::task::spawn_blocking(move || {
                    let result = {
                        let _one_at_a_time = lock(&reviewing);
                        forges
                            .for_repo(&pull_request.repo)
                            .and_then(|forge| forge.delete_pending_comment(&pull_request, &id))
                            .map_err(error_text)
                    };
                    send(&sender, Message::CommentDeleted(result));
                });
            }
            Effect::Review { request, written } => {
                let reviewing = self.reviewing.clone();
                let sender = self.sender.clone();
                let forges = self.forges.clone();
                tokio::task::spawn_blocking(move || {
                    let result = {
                        let _one_at_a_time = lock(&reviewing);
                        forges
                            .for_repo(&request.pull_request.repo)
                            .and_then(|forge| forge.review(&request))
                            .map_err(error_text)
                    };
                    let reviewed = Message::Reviewed {
                        request,
                        written: *written,
                        result,
                    };
                    send(&sender, reviewed);
                });
            }
            Effect::SetGithubBaseRemote(remote) => self.with_repo(move |repo, _| {
                let result = repo.set_github_base_remote(&remote).map_err(error_text);
                Message::GithubBaseRemoteSet(result)
            }),
            // Run by the event loop, which can hand them the terminal or replace the repository.
            Effect::RunEditor(_)
            | Effect::Commit { .. }
            | Effect::Amend
            | Effect::CommitInEditor
            | Effect::RewordHeadInEditor
            | Effect::RewordInEditor { .. }
            | Effect::MergeTool
            | Effect::OpenRepo { .. } => {}
            Effect::Probe(renderer) => {
                let sender = self.sender.clone();
                let git = self.git.clone();
                spawn_detached(move || {
                    let speaks = git.diff_renderers.get(renderer).is_some_and(speaks_osc1717);
                    send(&sender, Message::Probed { renderer, speaks });
                });
            }
            Effect::FindConsumers(request) => {
                let workdir = self.commands.workdir().to_owned();
                let sender = self.sender.clone();
                let git = self.git.clone();
                spawn_detached(move || {
                    let report = find_consumers(&git, &workdir, &request).map_err(error_text);
                    send(&sender, Message::FoundConsumers { request, report });
                });
            }
        }
    }
}

impl Runner {
    /// The git command a commit effect runs, and whether it needs the terminal: for git's
    /// editor, or as lazygit has it, for a passphrase when git signs the commit, unless
    /// `git.overrideGpg`.
    fn commit_command(&self, effect: &Effect) -> Result<(GitCommand, bool)> {
        let repo = lock(&self.repo);
        let signs = || signs_in_terminal(&self.git, || repo.signs_commits());
        Ok(match effect {
            Effect::Commit {
                summary,
                description,
                skip_hooks,
            } => (
                repo.commit_command(summary, description, *skip_hooks),
                signs()?,
            ),
            Effect::Amend => (repo.amend_command(), signs()?),
            Effect::RewordHeadInEditor => (repo.reword_head_in_editor_command(), true),
            Effect::MergeTool => (repo.mergetool_command(), true),
            Effect::RewordInEditor { base, hash } => {
                let reword =
                    TodoEdit::Change(vec![TodoChange::new(hash.clone(), TodoCommand::Reword)]);
                (
                    repo.rebase_in_editor_command(&sequence_editor()?, base.as_deref(), &reword)?,
                    true,
                )
            }
            _ => (repo.commit_in_editor_command(), true),
        })
    }

    /// Runs `command`, which runs `hook` if given, without the terminal, holding the repository
    /// so that a refresh doesn't take the index's lock from under it.
    fn commit_in_background(
        &self,
        command: GitCommand,
        status: Option<&'static str>,
        hook: Option<&'static str>,
    ) {
        let repo = self.repo.clone();
        let sender = self.sender.clone();
        tokio::task::spawn_blocking(move || {
            let repo = lock(&repo);
            let hooked = hook.is_some_and(|hook| has_hook(&sender, &repo, hook));
            let result = showing_hook(&sender, hooked, || command.run()).map_err(error_text);
            send(&sender, Message::Committed { status, result });
        });
    }

    /// Runs `command` in the terminal, as lazygit's `runSubprocess` does: shown first, and
    /// followed by a wait for enter so that its output can be read, always if it fails.
    async fn commit_in_terminal(
        &self,
        command: GitCommand,
        prompt_to_return: bool,
    ) -> Result<(), String> {
        let repo = self.repo.clone();
        tokio::task::spawn_blocking(move || {
            let _repo = lock(&repo);
            println!("\n{}\n", format!("+ {}", command.display()).blue());
            command.log();
            let status = command.std_command().status();
            let succeeded = status.as_ref().is_ok_and(std::process::ExitStatus::success);
            if prompt_to_return || !succeeded {
                print!("\n{}", "Press enter to return to poorgit".green());
                std::io::Write::flush(&mut stdout()).map_err(|error| error.to_string())?;
                std::io::stdin()
                    .read_line(&mut String::new())
                    .map_err(|error| error.to_string())?;
            }
            match status {
                Ok(status) if status.success() => Ok(()),
                Ok(status) => Err(format!("{} failed: {status}", command.display())),
                Err(error) => Err(format!("couldn't run {}: {error}", command.display())),
            }
        })
        .await
        .map_err(|error| error.to_string())?
    }

    /// Fetches without asking for credentials, then refreshes, as lazygit's background fetch
    /// does: a fetch that would need them is stopped.
    fn fetch_in_background(&self) {
        let repo = self.repo.clone();
        let sender = self.sender.clone();
        let fetch_all = self.git.fetch_all;
        spawn_detached(move || {
            // As lazygit's `FetchBackgroundCmdObj`, which isn't logged.
            let command = GitCommand {
                logged: false,
                ..lock(&repo).fetch_command(fetch_all)
            };
            if command.run_with_credentials(|_| None).is_err() {
                // As lazygit, a background fetch that fails, offline say, says nothing: the
                // next one may succeed, and the user can fetch to see why.
            }
            send(&sender, Message::Refresh);
        });
    }
}

/// The command that opens `paths`, which are relative to the working tree unless absolute. It is
/// made without the repository, which is busy while a commit's hooks run.
fn edit_command(
    commands: &Commands,
    os: &config::Os,
    paths: &[String],
    line: Option<u32>,
    diff: Option<&OfDiff>,
) -> Result<config::ShellCommand> {
    let paths = paths_to_open(commands.workdir(), paths, diff)?;
    let line = match (&paths[..], line, diff) {
        ([path], Some(line), Some(diff)) => Some(line_now(commands, path, line, diff)),
        _ => line,
    };
    let editor = config::guess_default_editor(commands.core_editor().as_deref());
    Ok(os.edit(&config::user_shell(), &editor, &paths, line))
}

/// Runs `job` on a thread that quitting doesn't wait for, as it does for tokio's blocking ones: for
/// what may be slow, such as the network, and loses nothing by being cut off.
fn spawn_detached(job: impl FnOnce() + Send + 'static) {
    std::thread::spawn(job);
}

/// Runs `command` in the user's shell while poorgit carries on, saying so if it fails.
fn run_in_background(sender: &Sender, command: String) {
    let sender = sender.clone();
    // The command may be an editor.
    spawn_detached(move || {
        // Not a pipe, which an application the command leaves running would hold open, and be
        // killed for writing to once poorgit quits.
        let result = tempfile::tempfile()
            .map_err(Into::into)
            .and_then(|printed| run_in_shell(&command, Some(printed)));
        if let Err(error) = result {
            send(&sender, Message::Notice(error_text(error)));
        }
    });
}

/// Runs `command` in the user's shell, as lazygit does, and waits for it. It has the terminal, or
/// if `printed` is given, prints there, which says why it failed.
fn run_in_shell(command: &str, mut printed: Option<File>) -> Result<()> {
    let mut shell = config::shell_command(command);
    if let Some(printed) = &printed {
        shell
            .stdin(std::process::Stdio::null())
            .stdout(printed.try_clone()?)
            .stderr(printed.try_clone()?);
    }
    let status = shell
        .status()
        .with_context(|| format!("couldn't run {command}"))?;
    if status.success() {
        return Ok(());
    }
    let mut output = Vec::new();
    if let Some(printed) = &mut printed {
        printed.rewind()?;
        printed.read_to_end(&mut output)?;
    }
    match output.to_str_lossy().trim() {
        "" => anyhow::bail!("{command} failed: {status}"),
        output => anyhow::bail!("{output}"),
    }
}

/// Runs `command` in the terminal, which has to be given to it first: it starts once awaited.
async fn run_in_terminal(command: String) -> Result<()> {
    tokio::task::spawn_blocking(move || run_in_shell(&command, None)).await?
}

/// Copies `text` to the clipboard, as `os` says to.
fn copy_to_clipboard(os: &config::Os, text: &str) -> Result<()> {
    use std::io::Write as _;
    let (mut command, input) = match os.copy_to_clipboard(text)? {
        config::Clipboard::Shell(command) => (config::shell_command(&command), ""),
        config::Clipboard::Tool(tool) => {
            let (program, args) = tool.split_first().context("no clipboard tool")?;
            let mut command = std::process::Command::new(program);
            command.args(args);
            (command, text)
        }
    };
    // Tools such as xclip and wl-copy stay behind to serve the clipboard, holding on to
    // whatever output they were given, so they get none to wait on.
    let mut child = command
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .with_context(|| format!("couldn't run {command:?}"))?;
    child
        .stdin
        .take()
        .context("no stdin for the clipboard")?
        .write_all(input.as_bytes())
        .context("couldn't give the clipboard the text")?;
    let status = child.wait()?;
    anyhow::ensure!(
        status.success(),
        "copying to the clipboard failed: {status}"
    );
    Ok(())
}

/// An error with its causes, for the UI to show.
fn error_text(error: anyhow::Error) -> String {
    format!("{error:#}")
}

impl From<anyhow::Error> for RebaseFailure {
    fn from(error: anyhow::Error) -> Self {
        Self::Failed(error_text(error))
    }
}

impl From<anyhow::Error> for BranchFailure {
    fn from(error: anyhow::Error) -> Self {
        Self::Failed(error_text(error))
    }
}

impl From<anyhow::Error> for SyncFailure {
    fn from(error: anyhow::Error) -> Self {
        if error.is::<Diverged>() {
            Self::Diverged
        } else {
            Self::Failed(error_text(error))
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Sends the event loop messages about the repository open when it was made, so that those
/// about one switched away from can be dropped.
#[derive(Clone)]
struct Sender {
    channel: UnboundedSender<(u64, Message)>,
    /// Counts the repositories opened.
    repo: u64,
}

impl Sender {
    /// The sender for the next repository opened.
    fn next(&self) -> Self {
        Self {
            channel: self.channel.clone(),
            repo: self.repo + 1,
        }
    }
}

/// The receiver only goes away once the UI has exited, when a late result has no one to inform.
fn send(sender: &Sender, message: Message) {
    if sender.channel.send((sender.repo, message)).is_err() {
        // UI already exited.
    }
}

/// The selected lines of a file, found again in its plain `diff`.
struct FoundLines<'a> {
    file: &'a PaneFile,
    diff: String,
    staging: Staging,
}

/// Finds the lines of `files` in each file's plain diff, for a patch of them to be applied, in
/// reverse where `reverse` says so of their side. Fails if those of any file are gone, so that
/// every file can be left as it was.
fn find_lines<'a>(
    repo: &Repo,
    git: &config::Git,
    files: &'a [SelectedLines],
    reverse: impl Fn(DiffSide) -> bool,
) -> Result<Vec<FoundLines<'a>>> {
    let options = diff_options(None, git);
    files
        .iter()
        .map(|SelectedLines { file, lines }| {
            let diff = repo.plain_diff(&file.paths(), file.side, &options)?;
            let path = file.path.to_str().with_context(|| {
                format!(
                    "can't make a patch of lines of {}, whose path isn't UTF-8",
                    file.path
                )
            })?;
            let staging = poorgit_diff::staging(&diff, lines, path, reverse(file.side))
                .with_context(|| format!("{path} has changed since its diff was shown"))?;
            Ok(FoundLines {
                file,
                diff,
                staging,
            })
        })
        .collect()
}

/// Stages the lines of `files`, or unstages those on the staged side.
fn stage(repo: &Repo, git: &config::Git, files: &[SelectedLines]) -> Result<()> {
    let is_staged = |side| side == DiffSide::Staged;
    for FoundLines { file, staging, .. } in find_lines(repo, git, files, is_staged)? {
        match staging {
            Staging::WholeFile => stage_whole_file(repo, file)?,
            Staging::Lines(patch) => repo.apply_to_index(&patch, is_staged(file.side))?,
        }
    }
    Ok(())
}

/// What discarding the lines of `files` from the working tree takes.
struct LinesDiscard {
    /// Makes the changes to discard.
    patch: String,
    /// The files that go whole, of which the index has only that they are to be added.
    new: Vec<BString>,
}

fn plan_discarding_lines(
    repo: &Repo,
    git: &config::Git,
    files: &[SelectedLines],
) -> Result<LinesDiscard> {
    let mut discard = LinesDiscard {
        patch: String::new(),
        new: Vec::new(),
    };
    for FoundLines {
        file,
        diff,
        staging,
    } in find_lines(repo, git, files, |_| true)?
    {
        let path = &file.path;
        if repo.is_submodule(path.as_bstr())? {
            anyhow::bail!(
                "{path} is a submodule. Discard its changes from the files panel instead."
            );
        }
        match staging {
            // Unlike a patch of its lines, git's own says whether the file is new, deleted, renamed
            // or of another mode.
            Staging::WholeFile => {
                let mut header = diff.lines().take_while(|line| !line.starts_with("@@"));
                if file.side == DiffSide::Unstaged
                    && header.any(|line| {
                        line.starts_with("new file mode ") || line.starts_with("rename to ")
                    })
                {
                    discard.new.push(path.clone());
                }
                discard.patch.push_str(&diff);
            }
            Staging::Lines(patch) => discard.patch.push_str(&patch),
        }
    }
    Ok(discard)
}

/// Stages `stagings`, or unstages those on the staged side, with the patches the `renderer`'s
/// `entityPatchCommand` prints, and gives the warnings it gave. Each patch is asked for once the
/// one before it is applied, since the renderer numbers units from the index as it then is.
fn stage_entities(
    repo: &Repo,
    git: &config::Git,
    renderer: usize,
    stagings: &[EntityStaging],
) -> Result<Vec<String>> {
    let renderer = git
        .diff_renderers
        .get(renderer)
        .context("The diff renderer has no entityPatchCommand")?;
    let options = diff_options(None, git);
    let mut warnings: Vec<String> = Vec::new();
    for EntityStaging {
        file,
        entity,
        units,
    } in stagings
    {
        let utf8 = |path: &BString| {
            path.to_str()
                .map(str::to_owned)
                .with_context(|| format!("can't stage an entity of {path}, whose path isn't UTF-8"))
        };
        let unstage = file.side == DiffSide::Staged;
        let path = utf8(&file.path)?;
        let old_path = match &file.previous_path {
            Some(previous_path) if unstage => Some(utf8(previous_path)?),
            _ => None,
        };
        let command = entity_patch_command(
            renderer,
            &EntityPatchValues {
                entity,
                units,
                path: &path,
                old_path: old_path.as_deref(),
                unstage,
            },
        )?;
        let patch = run_entity_patch_command(&command, repo.workdir())?;
        // A patch of every change the file has on this side is the file staged as a whole,
        // which applying it is not for a new, deleted or renamed file.
        let diff = repo.plain_diff(&file.paths(), file.side, &options)?;
        if poorgit_diff::makes_every_change(&patch.patch, &diff, unstage) {
            stage_whole_file(repo, file)?;
        } else {
            // The command prints the reversed patch itself to unstage.
            repo.apply_to_index(&patch.patch, false)?;
        }
        for warning in patch.warnings {
            if !warnings.contains(&warning) {
                warnings.push(warning);
            }
        }
    }
    Ok(warnings)
}

/// Stages `file` as a whole, or unstages it on the staged side.
fn stage_whole_file(repo: &Repo, file: &PaneFile) -> Result<()> {
    if file.side == DiffSide::Staged {
        repo.unstage(&file.paths())
    } else {
        repo.stage_file(file.path.as_ref())
    }
}

/// What depends on the entity `request` names, as its renderer's `consumersCommand` reports.
fn find_consumers(
    git: &config::Git,
    workdir: &Path,
    request: &ConsumersRequest,
) -> Result<Consumers> {
    let renderer = git
        .diff_renderers
        .get(request.renderer)
        .context("The diff renderer has no consumersCommand")?;
    let command = consumers_command(
        renderer,
        &ConsumersValues {
            entity: &request.entity,
            path: &request.path,
            depth: request.depth,
        },
    )?;
    run_consumers_command(&command, workdir)
}

/// Whether git runs a hook for `event` in `repo`, saying in the command log why if it can't tell.
fn has_hook(sender: &Sender, repo: &Repo, event: &str) -> bool {
    repo.has_hook(event).unwrap_or_else(|error| {
        let error = format!("Error finding {event} hooks: {error:#}");
        send(sender, Message::CommandLogged(Logged::Command(error)));
        false
    })
}

/// Runs `run`, with the command log shown while it does if it runs a hook (`hooked`), for what
/// the hook prints to be seen as it does.
fn showing_hook<T, E>(
    sender: &Sender,
    hooked: bool,
    run: impl FnOnce() -> Result<T, E>,
) -> Result<T, E> {
    if hooked {
        send(sender, Message::HookStarted);
    }
    let result = run();
    if hooked {
        let failed = result.is_err();
        send(sender, Message::HookFinished { failed });
    }
    result
}

/// Runs `op`, asking `ask` for whatever credentials git asks for.
fn sync(
    repo: &Mutex<Repo>,
    op: &SyncOp,
    fetch_all: bool,
    mut ask: impl FnMut(poorgit_git::Credential) -> Option<String>,
) -> Result<(), SyncFailure> {
    // The repository is held only to make the command: a question for credentials can take as
    // long as the user does to answer, and refreshes would wait on it.
    let command = {
        let locked = lock(repo);
        match op {
            SyncOp::Fetch => locked.fetch_command(fetch_all),
            SyncOp::Pull {
                upstream,
                reconcile,
            } => match upstream {
                Some(upstream) if locked.has_commits()? => {
                    locked.set_upstream(None, upstream)?;
                    locked.pull_command(None, *reconcile)
                }
                // git gives no upstream to a branch without commits but by pulling.
                upstream => locked.pull_command(upstream.as_ref(), *reconcile),
            },
            SyncOp::Push {
                branch,
                lease,
                target,
            } => {
                let push = locked.push(branch, lease.as_ref(), target);
                drop(locked);
                return match push.run(ask)? {
                    Some(tip) => Err(SyncFailure::Rejected(tip)),
                    None => Ok(()),
                };
            }
            SyncOp::PushTag { remote, tag } => locked.push_tag_command(remote, tag),
            SyncOp::FetchRemote(remote) => locked.fetch_remote_command(remote),
            SyncOp::DeleteRemoteBranches(branches) => {
                let deletes = locked.delete_remote_branches_commands(branches);
                drop(locked);
                for delete in deletes {
                    delete.run_with_credentials(&mut ask)?;
                }
                return Ok(());
            }
            SyncOp::DeleteBranches(deletion) => {
                check_deletion(&locked, deletion).map_err(SyncFailure::Deleting)?;
                let deletes = locked.delete_remote_branches_commands(&deletion.upstreams);
                drop(locked);
                for delete in deletes {
                    delete.run_with_credentials(&mut ask)?;
                }
                // Checked already, and with their upstreams gone, git can no longer tell that
                // they were merged into them.
                let checked = BranchDeletion {
                    force: true,
                    ..deletion.clone()
                };
                return delete_branches(&lock(repo), &checked).map_err(SyncFailure::Deleting);
            }
            SyncOp::FastForward(branches) => {
                drop(locked);
                return fast_forward(repo, branches, ask);
            }
        }
    };
    let printed = command.run_with_credentials(ask);
    if let SyncOp::Pull { .. } = op {
        return Ok(lock(repo).pulled(printed)?);
    }
    printed?;
    Ok(())
}

/// Fetches the upstreams of `branches` and brings them there, holding the repository only
/// while not fetching, as `sync` does.
fn fast_forward(
    repo: &Mutex<Repo>,
    branches: &[String],
    mut ask: impl FnMut(poorgit_git::Credential) -> Option<String>,
) -> Result<(), SyncFailure> {
    let (plans, fetches) = {
        let repo = lock(repo);
        let plans = branches
            .iter()
            .map(|branch| repo.plan_fast_forward(branch))
            .collect::<Result<Vec<_>>>()?;
        let fetches = repo.fetch_upstreams_commands(&plans);
        (plans, fetches)
    };
    for fetch in fetches {
        fetch.run_with_credentials(&mut ask)?;
    }
    Ok(lock(repo).fast_forward(&plans)?)
}

/// `paths` in full, and if they are of a `diff`, only those that exist, as lazygit's
/// `existingPathsInWorktreeOfDiff`: an editor would make the others as new files.
fn paths_to_open(workdir: &Path, paths: &[String], diff: Option<&OfDiff>) -> Result<Vec<PathBuf>> {
    let worktree = diff
        .and_then(|diff| diff.worktree.as_deref())
        .unwrap_or(workdir);
    let full: Vec<PathBuf> = paths
        .iter()
        .map(|path| {
            let path = Path::new(path);
            // A renderer may state a diff's paths in full.
            let full = worktree.join(path.strip_prefix(workdir).unwrap_or(path));
            // Without the root's `.`.
            full.components().collect()
        })
        .collect();
    if diff.is_none() {
        return Ok(full);
    }
    let existing: Vec<PathBuf> = full.iter().filter(|path| path.exists()).cloned().collect();
    if existing.is_empty() {
        match &full[..] {
            [path] => anyhow::bail!("{} isn't in the working tree", path.display()),
            _ => anyhow::bail!("None of the selected files are in the working tree"),
        }
    }
    Ok(existing)
}

/// Where line `line` of `diff` is in the file at `path` now, as lazygit's `AdjustLineNumber`.
fn line_now(commands: &Commands, path: &Path, line: u32, diff: &OfDiff) -> u32 {
    let commit = match &diff.version {
        // A line deleted from an emptied file is at line 0.
        Version::WorkingTree => return line.max(1),
        Version::Index => None,
        Version::Commit(hash) => Some(hash.as_str()),
    };
    let worktree = diff
        .worktree
        .as_deref()
        .unwrap_or_else(|| commands.workdir());
    commands
        .changes_since(commit, worktree, path)
        // Where git can't say, such as in a submodule, the file opens all the same.
        .map_or(line, |changes| poorgit_diff::line_after(&changes, line))
        .max(1)
}

/// Does `op`, saying so with `started`, unless it would lose more than is `accepted`, giving what
/// it would lose then.
fn discard(
    repo: &Repo,
    git: &config::Git,
    op: &DiscardOp,
    accepted: &[DiscardLoss],
    started: impl FnOnce(),
) -> Result<Vec<DiscardLoss>> {
    let asks = |losses: &[DiscardLoss]| loses_more(losses, accepted);
    match op {
        DiscardOp::Files {
            discards,
            files,
            directories,
        } => {
            let plan = repo.plan_discard(*discards, files, directories)?;
            if asks(plan.losses()) {
                return Ok(plan.losses().to_vec());
            }
            started();
            repo.carry_out(&plan)?;
        }
        DiscardOp::Lines { files, ask } => {
            let LinesDiscard { patch, new } = plan_discarding_lines(repo, git, files)?;
            if *ask {
                let paths = files.iter().map(|file| file.file.path.to_string());
                let losses = vec![DiscardLoss::Lines {
                    paths: paths.collect(),
                    patch: patch.clone(),
                }];
                if accepted.is_empty() {
                    return Ok(losses);
                }
                // Asking again wouldn't tell what is different.
                anyhow::ensure!(
                    accepted == losses,
                    "The changes are different from those you were asked about. Nothing was \
                     discarded."
                );
            }
            started();
            repo.discard_patch(&patch, &new)?;
        }
        DiscardOp::Submodule(path) => {
            started();
            repo.reset_submodule(path.as_bytes().as_bstr())?;
        }
        DiscardOp::Worktree(path) => {
            let losses = repo.worktree_losses(path)?;
            if asks(&losses) {
                return Ok(losses);
            }
            started();
            repo.remove_worktree(path, &losses)?;
        }
        DiscardOp::Checkout { hash, path } => {
            let path = path.as_bstr();
            let losses = repo.checkout_losses(hash, path, git.rename_similarity_threshold)?;
            if asks(&losses) {
                return Ok(losses);
            }
            started();
            repo.checkout_files(hash, path)?;
        }
        DiscardOp::Reset(reset) => {
            let plan = repo.plan_reset(reset)?;
            if asks(plan.losses()) {
                return Ok(plan.losses().to_vec());
            }
            started();
            repo.carry_out_reset(&plan)?;
        }
    }
    Ok(Vec::new())
}

/// Does `op`, as `discard`.
fn change_stash(
    repo: &Repo,
    op: &StashOp,
    accepted: &[DiscardLoss],
    started: impl FnOnce(),
) -> Result<Vec<DiscardLoss>> {
    if let StashOp::Apply(hash) | StashOp::Pop(hash) = op {
        let losses = repo.stash_losses(repo.stash_index(hash)?)?;
        if loses_more(&losses, accepted) {
            return Ok(losses);
        }
    }
    started();
    match op {
        StashOp::Push { kind, message } => repo.stash_push(*kind, message),
        StashOp::Apply(hash) => repo.stash_apply(repo.stash_index(hash)?),
        StashOp::Pop(hash) => repo.stash_pop(repo.stash_index(hash)?),
        StashOp::Drop(hash) => repo.stash_drop(repo.stash_index(hash)?),
        StashOp::Rename { hash, message } => repo.stash_rename(repo.stash_index(hash)?, message),
    }?;
    Ok(Vec::new())
}

const DISABLED_FOR_GPG: &str = "Feature not available for users using GPG.\n\nIf you are \
    using a passphrase agent (e.g. gpg-agent) so that you don't have to type your passphrase when \
    signing, you can enable this feature by adding\n\ngit:\n  overrideGpg: true\n\nto your \
    poorgit config file.";

/// Whether git signs, as `signs` says, where gpg asks for a passphrase in the terminal, as
/// lazygit's `NeedsGpgSubprocess`: not with `git.overrideGpg`, which says an agent has it.
fn signs_in_terminal(git: &config::Git, signs: impl FnOnce() -> Result<bool>) -> Result<bool> {
    Ok(!git.override_gpg && signs()?)
}

/// What git runs as the sequence editor: poorgit itself.
fn sequence_editor() -> Result<PathBuf> {
    std::env::current_exe().context("couldn't find poorgit's executable for git to run")
}

/// What `op` would lose for good.
fn rebase_losses(repo: &Repo, op: &RebaseOp) -> Result<Vec<DiscardLoss>> {
    let replaying = |base: &Option<String>| repo.replay_losses(base.as_deref(), None);
    match op {
        RebaseOp::Onto(rebase) => repo.rebase_onto_losses(rebase),
        RebaseOp::DiscardFromCommit { hash, stop, paths } => {
            repo.rebase_losses(hash, stop.base.as_deref(), paths)
        }
        RebaseOp::Start { base, edit } | RebaseOp::Move { base, edit, .. } => {
            repo.replay_losses(base.as_deref(), Some(edit))
        }
        RebaseOp::Reword { stop, .. } => replaying(&stop.base),
        RebaseOp::Patch { op, .. } => op
            .stop()
            .map_or_else(|| Ok(Vec::new()), |stop| replaying(&stop.base)),
        RebaseOp::Autosquash(commit) => {
            replaying(&commit.as_ref().map(|commit| format!("{commit}^")))
        }
        RebaseOp::RewordInEditor { base, .. }
        | RebaseOp::AmendAttribute {
            target: AmendTarget::Range { base, .. },
            ..
        }
        | RebaseOp::CreateAmend {
            with_changes: false,
            into_branch: Some(IntoBranch { base, .. }),
            ..
        } => replaying(base),
        RebaseOp::AmendTo { base, .. }
        | RebaseOp::CreateFixup {
            into_branch: Some(IntoBranch { base, .. }),
            ..
        }
        | RebaseOp::CreateAmend {
            into_branch: Some(IntoBranch { base, .. }),
            ..
        } => repo.amending_losses(base.as_deref()),
        RebaseOp::Merge { branch, .. } | RebaseOp::SquashMerge { branch, .. } => {
            repo.merge_losses(branch)
        }
        RebaseOp::CherryPick { hashes, .. } => repo.cherry_pick_losses(hashes),
        RebaseOp::Revert { hashes, .. } => repo.revert_losses(hashes),
        // These start no rebase.
        RebaseOp::ChangeTodos(_)
        | RebaseOp::MoveTodos { .. }
        | RebaseOp::DeleteUpdateRefs { .. }
        | RebaseOp::Step(..)
        | RebaseOp::StageAndContinue { .. }
        | RebaseOp::DiscardAndAbort { .. }
        | RebaseOp::Resume { .. }
        | RebaseOp::RewordHead { .. }
        | RebaseOp::AmendAttribute {
            target: AmendTarget::Head(_),
            ..
        }
        | RebaseOp::CreateFixup {
            into_branch: None, ..
        }
        | RebaseOp::CreateAmend {
            into_branch: None, ..
        } => Ok(Vec::new()),
    }
}

/// Does `op`, saying so with `started`, unless it would lose more than is `accepted`.
fn rebase(
    repo: &Repo,
    git: &config::Git,
    op: &RebaseOp,
    accepted: &[DiscardLoss],
    started: impl FnOnce(),
) -> Result<(), RebaseFailure> {
    let start = |base: &Option<String>, edit: &TodoEdit| {
        Ok(repo.rebase_command(&sequence_editor()?, base.as_deref(), edit)?)
    };
    // As lazygit's `DisabledForGPG`: these stop a rebase to commit at a commit, then continue,
    // and a commit git signs without the terminal fails partway where gpg asks for a passphrase.
    let steps = matches!(
        op,
        RebaseOp::Reword { .. }
            | RebaseOp::AmendAttribute {
                target: AmendTarget::Range { .. },
                ..
            }
            | RebaseOp::DiscardFromCommit { .. }
    ) || matches!(op, RebaseOp::Patch { op, .. } if !matches!(op, PatchOp::Apply { .. }));
    if steps && signs_in_terminal(git, || repo.signs_commits())? {
        return Err(RebaseFailure::Failed(DISABLED_FOR_GPG.to_owned()));
    }
    let losses = rebase_losses(repo, op)?;
    if loses_more(&losses, accepted) {
        return Err(RebaseFailure::WouldLose(losses));
    }
    started();
    match op {
        RebaseOp::Start { base, edit } | RebaseOp::Move { base, edit, .. } => {
            run_through(repo, start(base, edit)?)
        }
        RebaseOp::Onto(rebase) => {
            run_through(repo, repo.rebase_onto_command(&sequence_editor()?, rebase)?)
        }
        RebaseOp::ChangeTodos(changes) => Ok(repo.change_rebase_todos(changes)?),
        RebaseOp::MoveTodos { targets, by } => Ok(repo.move_rebase_todos(targets, *by)?),
        RebaseOp::Step(operation, OperationStep::Continue) => continue_operation(repo, *operation),
        RebaseOp::Step(operation, step) => {
            run_through(repo, repo.operation_command(*operation, *step))
        }
        RebaseOp::DiscardAndAbort { operation, files } => {
            let plan = repo.plan_discard(Discards::Unstaged, files, &[])?;
            repo.carry_out(&plan)?;
            run_through(
                repo,
                repo.operation_command(*operation, OperationStep::Abort),
            )
        }
        RebaseOp::CherryPick { hashes, stash } => stashed_around(repo, stash.as_deref(), || {
            run_through(repo, repo.cherry_pick_command(hashes)?)
        }),
        RebaseOp::Revert { hashes, stash } => stashed_around(repo, stash.as_deref(), || {
            run_through(repo, repo.revert_command(hashes)?)
        }),
        RebaseOp::Merge { branch, variant } => {
            let merge = repo.merge_command(branch, *variant, &git.merging.args);
            run_through(repo, merge?)
        }
        // As lazygit's `SquashMerge`: the message goes in even if the merge stopped for
        // conflicts, for the commit that finishes it.
        RebaseOp::SquashMerge {
            branch,
            message,
            commit,
        } => {
            let merge = repo.merge_command(branch, MergeVariant::Squash, &git.merging.args);
            let merge = run_through(repo, merge?);
            repo.set_squash_message(message)?;
            merge?;
            if *commit {
                let finish =
                    repo.operation_command(Operation::SquashMerge, OperationStep::Continue);
                run_through(repo, finish)?;
            }
            Ok(())
        }
        RebaseOp::Patch {
            patch,
            op: PatchOp::Apply { reverse, stage },
        } => {
            let text = custom_patch_text(patch, &custom_patch_diffs(repo, git, patch)?, *reverse)?;
            for path in stage {
                repo.stage_file(path.as_bytes().as_bstr())?;
            }
            Ok(repo.apply_patch(&text, *reverse)?)
        }
        RebaseOp::Patch { patch, op } => {
            let diffs = custom_patch_diffs(repo, git, patch)?;
            let forward = custom_patch_text(patch, &diffs, false)?;
            let reverse = custom_patch_text(patch, &diffs, true)?;
            run_patch_steps(repo, op.steps(&patch.commit, forward, reverse))
        }
        RebaseOp::DiscardFromCommit { hash, stop, paths } => {
            run_patch_steps(repo, Repo::discard_steps(hash, stop, paths))
        }
        RebaseOp::Resume { stage, steps } => {
            repo.stage_unstaged(stage)
                .map_err(|error| RebaseFailure::StepFailed {
                    error: error_text(error),
                    left: steps.clone(),
                })?;
            run_patch_steps(repo, steps.clone())
        }
        RebaseOp::StageAndContinue { operation, stage } => {
            repo.stage_unstaged(stage)?;
            continue_operation(repo, *operation)
        }
        RebaseOp::AmendAttribute { target, attribute } => match target {
            AmendTarget::Head(hash) => Ok(repo.amend_attribute_command(hash, attribute)?.run()?),
            // As lazygit's `GenericAmend`: stopped at each commit, it is `HEAD` to amend.
            AmendTarget::Range { base, hashes } => {
                let stop_at_each = TodoEdit::Change(
                    hashes
                        .iter()
                        .map(|hash| TodoChange::new(hash.clone(), TodoCommand::Edit))
                        .collect(),
                );
                run_through(repo, start(base, &stop_at_each)?)?;
                for hash in hashes {
                    repo.amend_attribute_command(hash, attribute)?.run()?;
                    continue_operation(repo, Operation::Rebase)?;
                }
                Ok(())
            }
        },
        RebaseOp::RewordHead {
            summary,
            description,
            ..
        } => Ok(repo.reword_head_command(summary, description).run()?),
        RebaseOp::Reword {
            stop,
            summary,
            description,
            ..
        } => ended(
            repo,
            repo.reword_commit(&sequence_editor()?, stop, summary, description),
        ),
        // Run in the terminal, now that there is nothing to ask.
        RebaseOp::RewordInEditor { .. } => Ok(()),
        RebaseOp::AmendTo { base, hash } => ended(
            repo,
            repo.amend_into_commit(&sequence_editor()?, base.as_deref(), hash),
        ),
        RebaseOp::Autosquash(commit) => {
            run_through(repo, repo.autosquash_command(commit.as_deref()))
        }
        RebaseOp::DeleteUpdateRefs {
            references,
            changes,
        } => Ok(repo
            .delete_update_ref_todos_command(&sequence_editor()?, references, changes)?
            .run()?),
        RebaseOp::CreateFixup { hash, into_branch } => {
            repo.fixup_commit_command(hash).run()?;
            move_into_branch(repo, into_branch.as_ref(), start)
        }
        RebaseOp::CreateAmend {
            original_subject,
            summary,
            description,
            with_changes,
            into_branch,
            ..
        } => {
            repo.amend_commit_command(original_subject, summary, description, *with_changes)
                .run()?;
            move_into_branch(repo, into_branch.as_ref(), start)
        }
    }
}

/// Continues `operation` as lazygit's `GenericMergeOrRebaseAction` does, readying a cherry-pick
/// or revert of several commits so that git doesn't skip the commit it stopped before.
fn continue_operation(repo: &Repo, operation: Operation) -> Result<(), RebaseFailure> {
    let repeated = match operation {
        Operation::CherryPick | Operation::Revert => repo.repeat_current_sequencer_todo()?,
        Operation::Rebase => return ended(repo, repo.continue_rebase()),
        _ => None,
    };
    let continued = run_through(
        repo,
        repo.operation_command(operation, OperationStep::Continue),
    );
    if continued.is_err()
        && let Some(repeated) = repeated
    {
        repeated.undo()?;
    }
    continued
}

/// Runs `run` with the working tree's changes stashed as `stash` if given, popping them once it
/// is done, as lazygit's paste and revert do, and leaving them for the user where it stopped for
/// conflicts.
fn stashed_around(
    repo: &Repo,
    stash: Option<&str>,
    run: impl FnOnce() -> Result<(), RebaseFailure>,
) -> Result<(), RebaseFailure> {
    if let Some(message) = stash {
        repo.stash_push(StashKind::Tracked, message)?;
    }
    run()?;
    if let Some(message) = stash {
        repo.unstash(message)
            .map_err(|error| RebaseFailure::NotPutBack(error_text(error)))?;
    }
    Ok(())
}

/// Moves the commit just made, `HEAD`, to the end of the stacked branch `into_branch` names.
fn move_into_branch(
    repo: &Repo,
    into_branch: Option<&IntoBranch>,
    start: impl Fn(&Option<String>, &TodoEdit) -> Result<GitCommand, RebaseFailure>,
) -> Result<(), RebaseFailure> {
    let Some(into_branch) = into_branch else {
        return Ok(());
    };
    let fixup = repo.head_hash()?;
    let edit = TodoEdit::MoveFixupDown {
        original: into_branch.head.clone(),
        fixup,
        change_to_fixup: false,
    };
    run_through(repo, start(&into_branch.base, &edit)?)
}

fn run_patch_steps(repo: &Repo, mut steps: Vec<PatchStep>) -> Result<(), RebaseFailure> {
    match repo.run_patch_steps(sequence_editor, &mut steps) {
        Ok(Ran::Done) => Ok(()),
        Ok(Ran::Conflicts) => Err(stopped_for_conflicts(repo, steps)),
        Err(error) => Err(RebaseFailure::StepFailed {
            error: error_text(error),
            left: steps,
        }),
    }
}

/// The comment `text` with the lines it is on, from each file's plain diff.
fn write_comment(repo: &Repo, git: &config::Git, on: &CommentOn, text: String) -> Result<Comment> {
    let options = diff_options(None, git);
    let (of, diffs): (String, Vec<(&FileLines, String)>) = match on {
        CommentOn::Changes(files) => {
            let staged = files.iter().any(|(file, _)| file.side == DiffSide::Staged);
            let of = if staged { "staged" } else { "unstaged" };
            let diffs = files
                .iter()
                .map(|(file, lines)| {
                    Ok((lines, repo.plain_diff(&file.paths(), file.side, &options)?))
                })
                .collect::<Result<_>>()?;
            (format!("{of} changes"), diffs)
        }
        CommentOn::Commit { hash, files } => {
            let paths: Vec<&BStr> = files
                .iter()
                .map(|lines| lines.path.as_bytes().as_bstr())
                .collect();
            let diffs = repo.commit_plain_diffs(hash, &paths, &options)?;
            (format!("commit {hash}"), files.iter().zip(diffs).collect())
        }
    };
    let files = diffs
        .into_iter()
        .map(|(lines, diff)| {
            Ok(CommentedFile {
                path: lines.path.clone(),
                lines: lines.describe(),
                diff: lines.excerpt(&diff).with_context(|| {
                    format!("{} has changed since its diff was shown", lines.path)
                })?,
            })
        })
        .collect::<Result<_>>()?;
    Ok(Comment {
        text,
        workdir: repo.workdir().to_owned(),
        of,
        files,
    })
}

/// The diff in its commit of each of the custom patch's files.
fn custom_patch_diffs(repo: &Repo, git: &config::Git, patch: &CustomPatch) -> Result<Vec<String>> {
    let paths: Vec<&BStr> = patch
        .files()
        .map(|path| path.as_bytes().as_bstr())
        .collect();
    repo.commit_plain_diffs(&patch.commit, &paths, &diff_options(None, git))
}

/// The custom patch's text, for `git apply`, or with `reverse`, `git apply --reverse`: each of
/// its files' part of that file's diff among `diffs`.
fn custom_patch_text(patch: &CustomPatch, diffs: &[String], reverse: bool) -> Result<String> {
    let mut text = String::new();
    for (path, diff) in patch.files().zip(diffs) {
        let file_patch = patch.file_patch(path, diff, reverse).with_context(|| {
            format!(
                "{path} has changed in {} since the patch was built",
                patch.commit
            )
        })?;
        text.push_str(&file_patch);
    }
    anyhow::ensure!(
        !text.is_empty(),
        "Patch is still empty. Add some files or lines to your patch first."
    );
    Ok(text)
}

/// Runs `command`, a rebase or a step of what is under way, through to the conflicts it may
/// stop for.
fn run_through(repo: &Repo, command: GitCommand) -> Result<(), RebaseFailure> {
    ended(repo, repo.run_to_conflicts(command))
}

fn ended(repo: &Repo, ran: Result<Ran>) -> Result<(), RebaseFailure> {
    match ran {
        Ok(Ran::Done) => Ok(()),
        Ok(Ran::Conflicts) => Err(stopped_for_conflicts(repo, Vec::new())),
        Err(error) => Err(error.into()),
    }
}

fn stopped_for_conflicts(repo: &Repo, left: Vec<PatchStep>) -> RebaseFailure {
    RebaseFailure::Conflicts {
        operation: repo.operation(),
        left,
    }
}

fn change_branches(repo: &Repo, op: &BranchOp) -> Result<(), BranchFailure> {
    match op {
        BranchOp::Checkout(name) if !repo.resolves(name) => Err(BranchFailure::NotFound),
        BranchOp::Checkout(_)
        | BranchOp::CheckoutPrevious
        | BranchOp::CheckoutRemote(_)
        | BranchOp::Create { .. } => {
            checkout(repo, op, &[]).map_err(|error| branch_failure(error, Vec::new()))
        }
        BranchOp::Rename { from, to } => Ok(repo.rename_branch(from, to)?),
        BranchOp::SetUpstream { branch, upstream } => {
            Ok(repo.set_upstream(Some(branch), upstream)?)
        }
        BranchOp::UnsetUpstream(branch) => Ok(repo.unset_upstream(branch)?),
        BranchOp::Delete(deletion) => delete_branches(repo, deletion),
    }
}

/// Checks out as `op` says, if it is a checkout, unless that would lose more than is `accepted`.
fn checkout(repo: &Repo, op: &BranchOp, accepted: &[DiscardLoss]) -> anyhow::Result<()> {
    match op {
        BranchOp::Checkout(name) => repo.checkout(name, accepted),
        BranchOp::CheckoutPrevious => repo.checkout_previous(accepted),
        BranchOp::CheckoutRemote(name) => repo.checkout_remote_branch(name, accepted),
        BranchOp::Create { name, base } => repo.create_branch(name, base.as_deref(), accepted),
        _ => anyhow::bail!("{op:?} isn't a checkout"),
    }
}

/// Why a checkout that could lose what is `accepted` failed, telling what is in its way apart.
fn branch_failure(error: anyhow::Error, accepted: Vec<DiscardLoss>) -> BranchFailure {
    if error.is::<ChangesInTheWay>() {
        return BranchFailure::ChangesInTheWay { accepted };
    }
    match error.downcast() {
        Ok(WouldLose(losses)) => BranchFailure::Losing(losses),
        Err(error) => error.into(),
    }
}

/// Deletes branches, once `check_deletion` finds nothing to ask about.
fn delete_branches(repo: &Repo, deletion: &BranchDeletion) -> Result<(), BranchFailure> {
    let losses = check_deletion(repo, deletion)?;
    match &deletion.worktrees {
        LeftWorktrees::None => {}
        LeftWorktrees::Detach(paths) => {
            for path in paths {
                repo.detach_worktree(path)?;
            }
        }
        LeftWorktrees::Remove { paths, .. } => {
            for path in paths {
                repo.remove_worktree(path, &losses)?;
            }
        }
    }
    Ok(repo.delete_branches(&deletion.names)?)
}

/// What removing the worktrees the branches are checked out in would lose, unless deleting them
/// would lose commits, or that loses more than was accepted: lazygit asks first about each.
fn check_deletion(
    repo: &Repo,
    deletion: &BranchDeletion,
) -> Result<Vec<DiscardLoss>, BranchFailure> {
    if !deletion.force {
        for name in &deletion.names {
            if !repo.is_merged(name)? {
                return Err(BranchFailure::NotMerged);
            }
        }
    }
    let LeftWorktrees::Remove { paths, accepted } = &deletion.worktrees else {
        return Ok(Vec::new());
    };
    let mut losses = Vec::new();
    for path in paths {
        losses.extend(repo.worktree_losses(path)?);
    }
    if loses_more(&losses, accepted) {
        return Err(BranchFailure::Losing(losses));
    }
    Ok(losses)
}

fn read_snapshot(
    repo: &Mutex<Repo>,
    git: &config::Git,
    commit_limit: Option<usize>,
) -> Result<Snapshot> {
    let mut repo = lock(repo);
    repo.reopen()?;
    let workdir = repo.workdir().to_owned();
    // Status, the slowest read, runs beside the others, on a repository of its own.
    let (snapshot, commits) = std::thread::scope(|scope| -> Result<_> {
        let status = scope.spawn(|| -> Result<Vec<poorgit_git::File>> {
            let repo = Repo::open(&workdir)?;
            let mut files = repo.status(git.rename_similarity_threshold)?;
            if git.auto_stage_resolved_conflicts && repo.stage_resolved_conflicts(&files)? {
                files = repo.status(git.rename_similarity_threshold)?;
            }
            Ok(files)
        });
        let refs = repo.refs()?;
        let mut commits = repo.sequencer_commits()?;
        commits.extend(repo.rebasing_commits()?);
        commits.extend(repo.commits(
            &refs,
            commit_limit.unwrap_or(usize::MAX),
            &git.main_branches,
        )?);
        let snapshot = Snapshot {
            head: refs.head().clone(),
            files: Vec::new(),
            commits: GraphedCommits::default(),
            commit_limit,
            branches: repo.branches(&refs)?,
            remotes: repo.remotes(&refs)?,
            pushes_to_current: repo.pushes_to_current(),
            updates_refs: repo.updates_refs(),
            stash: repo.reflog("refs/stash")?,
            reflog: repo.reflog("HEAD")?,
            tags: repo.tags()?,
            operation: repo.operation(),
            rebased_branch: repo.rebased_branch(),
            aborted_merge: repo.aborted_merge()?,
            worktrees: repo.worktrees()?,
            submodules: repo.submodules()?,
        };
        let files = status
            .join()
            .map_err(|_| anyhow::anyhow!("reading the status panicked"))??;
        Ok((Snapshot { files, ..snapshot }, commits))
    })?;
    // Working out the graph of a long history takes a while, and needs no repository.
    drop(repo);
    Ok(Snapshot {
        commits: commits.into(),
        ..snapshot
    })
}

fn start_render(
    pane: PaneId,
    commands: &Commands,
    git: &config::Git,
    values: &Values,
    request: &DiffRequest,
    rows_wanted: usize,
    sender: &Sender,
) -> Result<Render> {
    let renderer = request
        .renderer
        .and_then(|index| git.diff_renderers.get(index));
    let paths: Vec<&BStr> = request.paths.iter().map(AsRef::as_ref).collect();
    let command = |renderer| {
        let options = diff_options(renderer, git);
        match &request.source {
            Source::Side(side) => {
                let directory = match side {
                    DiffSide::Untracked => {
                        commands.untracked_directory_command(request.path.as_ref())?
                    }
                    DiffSide::Unstaged | DiffSide::Staged => None,
                };
                match directory {
                    Some(command) => Ok(command),
                    None => commands.diff_command(&paths, *side, &options),
                }
            }
            Source::Commit(hash) => commands.show_command(hash, &paths, &options),
            Source::Log { branch, .. } => Ok(commands.branch_log_command(branch)),
            Source::Stash(index) => Ok(commands.stash_show_command(*index, &options)),
            Source::CommitFile { hash, parent } => {
                commands.commit_diff_command(hash, parent.as_deref(), &paths, &options)
            }
            Source::CommitRange { parent, last, .. } => {
                Ok(commands.range_diff_command(parent.as_deref(), last, &options))
            }
        }
    };
    // As lazygit's `PrefixForWidth`, a rule under a log's header spans the pane.
    let prefix = match &request.source {
        Source::Log {
            header: Some(header),
            ..
        } => format!("{header}\r\n{}\r\n", "─".repeat(values.width.into())).into_bytes(),
        _ => Vec::new(),
    };
    let start = |command, renderer| {
        let sender = sender.clone();
        let request = request.clone();
        let on_update = move |update: Result<Update>| {
            let rendered = Message::Rendered {
                pane,
                request: request.clone(),
                update: update.map_err(error_text),
            };
            send(&sender, rendered);
        };
        Render::start(
            command,
            prefix.clone(),
            renderer,
            values,
            rows_wanted,
            on_update,
        )
    };
    match start(command(renderer)?, renderer) {
        // As lazygit does, git's own diff stands in for a renderer whose command can't be used.
        Err(error) if renderer.is_some() => {
            send(sender, Message::Notice(error_text(error)));
            start(command(None)?, None)
        }
        result => result,
    }
}

fn mouse(event: &MouseEvent) -> Option<Mouse> {
    match event.kind {
        MouseEventKind::Down(MouseButton::Left) => Some(Mouse::Click),
        MouseEventKind::Drag(MouseButton::Left) => Some(Mouse::Drag),
        MouseEventKind::Up(MouseButton::Left) => Some(Mouse::Release),
        MouseEventKind::ScrollUp => Some(Mouse::ScrollUp),
        MouseEventKind::ScrollDown => Some(Mouse::ScrollDown),
        _ => None,
    }
}

/// The config's key for a terminal's key event. Shift is in a character's case already.
fn key(event: &KeyEvent) -> Option<Key> {
    let code = match event.code {
        KeyCode::Char(character) => keybindings::KeyCode::Char(character),
        KeyCode::F(number) => keybindings::KeyCode::F(number),
        KeyCode::Insert => keybindings::KeyCode::Insert,
        KeyCode::Delete => keybindings::KeyCode::Delete,
        KeyCode::Home => keybindings::KeyCode::Home,
        KeyCode::End => keybindings::KeyCode::End,
        KeyCode::PageUp => keybindings::KeyCode::PageUp,
        KeyCode::PageDown => keybindings::KeyCode::PageDown,
        KeyCode::Up => keybindings::KeyCode::Up,
        KeyCode::Down => keybindings::KeyCode::Down,
        KeyCode::Left => keybindings::KeyCode::Left,
        KeyCode::Right => keybindings::KeyCode::Right,
        KeyCode::Tab => keybindings::KeyCode::Tab,
        KeyCode::BackTab => keybindings::KeyCode::BackTab,
        KeyCode::Enter => keybindings::KeyCode::Enter,
        KeyCode::Esc => keybindings::KeyCode::Esc,
        KeyCode::Backspace => keybindings::KeyCode::Backspace,
        _ => return None,
    };
    let modifiers = event.modifiers;
    Some(Key {
        code,
        ctrl: modifiers.contains(KeyModifiers::CONTROL),
        alt: modifiers.contains(KeyModifiers::ALT),
        shift: modifiers.contains(KeyModifiers::SHIFT)
            && !matches!(
                code,
                keybindings::KeyCode::Char(_) | keybindings::KeyCode::BackTab
            ),
        meta: modifiers.contains(KeyModifiers::META),
    })
}

#[cfg(test)]
mod tests {
    use poorgit_diff::ChangeLine;
    use poorgit_git::test_support::git;
    use poorgit_git::{PatchText, RebaseStop};
    use pretty_assertions::assert_eq;

    use super::*;
    use crate::popup::Popup;
    use poorgit_git::NewUpstream;

    /// A repo with `file1` committed as `before`, then changed to `after`.
    fn repo_with(before: &str, after: &str) -> Result<(tempfile::TempDir, Repo)> {
        let dir = tempfile::tempdir()?;
        git(dir.path(), &["init", "-q", "-b", "main"])?;
        std::fs::write(dir.path().join("file1"), before)?;
        git(dir.path(), &["add", "file1"])?;
        git(dir.path(), &["commit", "-q", "-m", "one"])?;
        std::fs::write(dir.path().join("file1"), after)?;
        let repo = Repo::open(dir.path())?;
        Ok((dir, repo))
    }

    #[test]
    fn deletes_no_remote_branch_while_its_local_one_would_lose_commits() -> Result<()> {
        let upstream = tempfile::tempdir()?;
        git(upstream.path(), &["init", "-q", "--bare", "-b", "main"])?;
        let (dir, _) = repo_with("one\n", "one\n")?;
        let path = dir.path();
        let url = upstream.path().to_string_lossy();
        git(path, &["remote", "add", "origin", &url])?;
        git(path, &["push", "-q", "-u", "origin", "main"])?;
        git(path, &["switch", "-q", "-c", "feature"])?;
        git(path, &["commit", "-q", "--allow-empty", "-m", "pushed"])?;
        git(path, &["push", "-q", "-u", "origin", "feature"])?;
        git(path, &["commit", "-q", "--allow-empty", "-m", "not pushed"])?;
        git(path, &["switch", "-q", "main"])?;
        let repo = Mutex::new(Repo::open(path)?);
        let deletion = |force| {
            SyncOp::DeleteBranches(BranchDeletion {
                names: vec!["feature".into()],
                force,
                worktrees: LeftWorktrees::None,
                upstreams: vec![NewUpstream {
                    remote: "origin".into(),
                    branch: "feature".into(),
                }],
            })
        };
        let remote_branches = || git(upstream.path(), &["branch", "--format=%(refname:short)"]);

        assert_eq!(
            sync(&repo, &deletion(false), false, |_| None),
            Err(SyncFailure::Deleting(BranchFailure::NotMerged))
        );
        assert_eq!(remote_branches()?, "feature\nmain\n");
        assert_eq!(sync(&repo, &deletion(true), false, |_| None), Ok(()));
        assert_eq!(remote_branches()?, "main\n");
        assert_eq!(git(path, &["branch", "--list", "feature"])?, "");
        Ok(())
    }

    #[test]
    fn refuses_to_abort_over_what_replaced_a_file() -> Result<()> {
        let (dir, _) = repo_with("base\n", "base\n")?;
        let path = dir.path();
        let commit = |name: &str, contents: &str| -> Result<()> {
            std::fs::write(path.join(name), contents)?;
            git(path, &["add", "."])?;
            git(path, &["commit", "-q", "-m", name])?;
            Ok(())
        };
        commit("merged", "base\n")?;
        git(path, &["switch", "-q", "-c", "topic"])?;
        commit("merged", "topic\n")?;
        commit("file1", "topic\n")?;
        git(path, &["switch", "-q", "main"])?;
        commit("file1", "main\n")?;
        assert!(git(path, &["merge", "topic"]).is_err());
        std::fs::remove_file(path.join("merged"))?;
        std::fs::create_dir(path.join("merged"))?;
        std::fs::write(path.join("merged/mine"), "mine\n")?;

        let repo = Repo::open(path)?;
        let mut files = repo.status(50)?;
        files.retain(|file| &file.short_status == b"MD");
        let abort = RebaseOp::DiscardAndAbort {
            operation: Operation::Merge,
            files,
        };
        assert!(rebase(&repo, &config::Git::default(), &abort, &[], || ()).is_err());
        assert!(path.join("merged/mine").exists());
        Ok(())
    }

    /// Checks that poorgit quits without waiting for what `start` starts, which takes 3 seconds.
    fn assert_quits_during(start: impl FnOnce()) -> Result<()> {
        let runtime = tokio::runtime::Runtime::new()?;
        runtime.block_on(async {
            start();
            tokio::time::sleep(Duration::from_millis(200)).await;
        });
        let quitting = Instant::now();
        drop(runtime);
        assert!(quitting.elapsed() < Duration::from_secs(2));
        Ok(())
    }

    #[test]
    fn quits_while_an_editor_is_open() -> Result<()> {
        let (channel, _receiver) = mpsc::unbounded_channel();
        assert_quits_during(|| run_in_background(&Sender { channel, repo: 0 }, "sleep 3".into()))
    }

    #[test]
    fn quits_while_fetching_in_the_background() -> Result<()> {
        let (dir, repo) = repo_with("one\n", "one\n")?;
        git(dir.path(), &["remote", "add", "origin", "."])?;
        let slow = "touch fetching; sleep 3;";
        git(dir.path(), &["config", "remote.origin.uploadpack", slow])?;
        let runner = runner(repo);
        assert_quits_during(|| runner.fetch_in_background())?;
        assert!(dir.path().join("fetching").exists());
        Ok(())
    }

    #[test]
    fn stops_waiting_for_a_credential_on_quitting() -> Result<()> {
        let (_dir, repo) = repo_with("one\n", "one\n")?;
        let (channel, mut requests) = mpsc::unbounded_channel();
        let runner = Runner {
            sender: Sender { channel, repo: 0 },
            ..runner(repo)
        };
        let mut ask = runner.ask_for_credentials();
        let (answered, answers) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            // The second is asked for once poorgit has quit.
            for _ in 0..2 {
                if answered
                    .send(ask(poorgit_git::Credential::Password))
                    .is_err()
                {
                    return;
                }
            }
        });
        assert!(requests.blocking_recv().is_some());
        drop(runner);
        for _ in 0..2 {
            assert_eq!(answers.recv_timeout(Duration::from_secs(5))?, None);
        }
        Ok(())
    }

    #[test]
    fn finds_the_editor_while_a_commits_hooks_run() -> Result<()> {
        let (_dir, repo) = repo_with("one\n", "two\n")?;
        let repo = Arc::new(Mutex::new(repo));
        let (channel, mut receiver) = mpsc::unbounded_channel();
        let mut config = Config::default();
        config.os.edit = "edit {{filename}}".into();
        config.os.edit_in_terminal = Some(true);
        let sender = Sender { channel, repo: 0 };
        let mut runner = Runner::new(
            repo.clone(),
            sender,
            &config,
            Forges::default(),
            Background::Dark,
            None,
        );
        let runtime = tokio::runtime::Runtime::new()?;
        let _entered = runtime.enter();
        let _committing = lock(&repo);
        runner.run(Effect::Edit {
            paths: vec!["file1".into()],
            line: None,
            diff: None,
        });
        let found = runtime.block_on(async {
            tokio::time::timeout(Duration::from_secs(5), receiver.recv()).await
        });
        assert!(
            matches!(&found, Ok(Some((_, Message::EditorFound(command)))) if command.starts_with("edit ")),
            "{found:?}"
        );
        Ok(())
    }

    #[test]
    fn says_why_a_command_in_the_background_failed() {
        for (command, notice) in [
            ("echo no such app >&2; exit 3", "no such app"),
            ("exit 3", "exit 3 failed: exit status: 3"),
        ] {
            let (channel, mut receiver) = mpsc::unbounded_channel();
            run_in_background(&Sender { channel, repo: 0 }, command.into());
            let message = receiver.blocking_recv();
            assert!(
                matches!(&message, Some((0, Message::Notice(text))) if text == notice),
                "{message:?}"
            );
        }
    }

    #[test]
    fn opens_a_diffs_files_that_exist() -> Result<()> {
        let dir = tempfile::tempdir()?;
        std::fs::write(dir.path().join("a"), "")?;
        let open = |paths: &[&str]| {
            let paths: Vec<String> = paths.iter().map(ToString::to_string).collect();
            let diff = OfDiff {
                worktree: None,
                version: Version::WorkingTree,
            };
            paths_to_open(dir.path(), &paths, Some(&diff)).map_err(error_text)
        };
        assert_eq!(open(&["a", "gone"]), Ok(vec![dir.path().join("a")]));
        let gone = dir.path().join("gone");
        assert_eq!(
            open(&["gone"]),
            Err(format!("{} isn't in the working tree", gone.display()))
        );
        assert_eq!(
            open(&["gone", "gone2"]),
            Err("None of the selected files are in the working tree".into())
        );
        Ok(())
    }

    #[test]
    fn follows_a_diffs_line_to_where_it_is_now() -> Result<()> {
        let (dir, repo) = repo_with("4\n5\n6\n", "1\n2\n3\n4\n5\n6\n")?;
        let linked = tempfile::tempdir()?;
        let other = linked.path().join("other");
        git(dir.path(), &["branch", "feature"])?;
        git(
            dir.path(),
            &["worktree", "add", "-q", &other.to_string_lossy(), "feature"],
        )?;
        std::fs::write(other.join("file1"), "3\n4\n5\n6\n")?;
        let emptied = OfDiff {
            worktree: None,
            version: Version::WorkingTree,
        };
        let commands = repo.commands();
        let path = dir.path().join("file1");
        assert_eq!(line_now(&commands, &path, 0, &emptied), 1);
        let line = |version, worktree: Option<&Path>| {
            let diff = OfDiff {
                worktree: worktree.map(Path::to_owned),
                version,
            };
            let path = worktree.unwrap_or(repo.workdir()).join("file1");
            line_now(&commands, &path, 2, &diff)
        };
        assert_eq!(line(Version::WorkingTree, None), 2);
        assert_eq!(line(Version::Index, None), 5);
        assert_eq!(line(Version::Commit("HEAD".into()), None), 5);
        assert_eq!(line(Version::Commit("HEAD".into()), Some(&other)), 3);
        assert_eq!(line(Version::Commit("gone".into()), None), 2, "unknown");
        Ok(())
    }

    /// A repository whose `file1` each commit writes anew, so that they conflict once one below
    /// them changes.
    struct Conflicting {
        dir: tempfile::TempDir,
        repo: Repo,
    }

    impl Conflicting {
        fn new() -> Result<Self> {
            let (dir, _) = repo_with("base\n", "base\n")?;
            git(dir.path(), &["config", "user.name", "poorgit"])?;
            git(dir.path(), &["config", "user.email", "poorgit@example.com"])?;
            let repo = Repo::open(dir.path())?;
            Ok(Self { dir, repo })
        }

        fn git(&self, args: &[&str]) -> Result<String> {
            git(self.dir.path(), args)
        }

        fn commit(&self, name: &str) -> Result<()> {
            std::fs::write(self.dir.path().join("file1"), name)?;
            self.git(&["commit", "-q", "-am", name])?;
            Ok(())
        }

        /// Starts a rebase onto `base` whose todos `perl` edits.
        fn start_rebase(&self, base: &str, perl: &str) -> Result<()> {
            let editor = format!("sequence.editor=perl -ni -e '{perl}; print'");
            self.git(&["-c", &editor, "rebase", "-i", "--rebase-merges", base])?;
            Ok(())
        }

        fn step(&self, operation: Operation, step: OperationStep) -> Result<(), RebaseFailure> {
            let op = RebaseOp::Step(operation, step);
            rebase(&self.repo, &config::Git::default(), &op, &[], || ())
        }
    }

    fn conflicts(operation: Operation) -> Result<(), RebaseFailure> {
        Err(RebaseFailure::Conflicts {
            operation: Some(operation),
            left: Vec::new(),
        })
    }

    #[test]
    fn stops_for_a_merge_in_a_rebase_and_then_for_the_rebase_itself() -> Result<()> {
        let stopped = Conflicting::new()?;
        stopped.commit("older")?;
        stopped.git(&["switch", "-q", "-c", "topic", "HEAD~1"])?;
        stopped.commit("topic")?;
        stopped.git(&["switch", "-q", "main"])?;
        assert!(stopped.git(&["merge", "topic"]).is_err());
        stopped.commit("merge")?;
        stopped.commit("newer")?;
        let head = stopped.repo.head_hash()?;
        stopped.start_rebase("HEAD~3", "s/^pick (.* older)$/edit $1/")?;
        stopped.git(&["commit", "-q", "--amend", "-m", "reworded"])?;

        let go_on = || stopped.step(Operation::Rebase, OperationStep::Continue);
        assert_eq!(go_on(), conflicts(Operation::Merge));
        assert_eq!(stopped.step(Operation::Merge, OperationStep::Abort), Ok(()));
        assert_eq!(stopped.repo.operation(), Some(Operation::Rebase));
        assert_eq!(
            go_on(),
            conflicts(Operation::Rebase),
            "`newer`, without the merge"
        );
        assert_eq!(
            stopped.step(Operation::Rebase, OperationStep::Abort),
            Ok(())
        );
        assert_eq!(stopped.repo.operation(), None);
        assert_eq!(stopped.repo.head_hash()?, head);
        Ok(())
    }

    #[test]
    fn gives_back_a_patchs_steps_where_conflicts_arent_resolved_yet() -> Result<()> {
        let stopped = Conflicting::new()?;
        stopped.commit("dropped")?;
        stopped.commit("newer")?;
        assert!(
            stopped
                .start_rebase("HEAD~2", "next if / dropped$/")
                .is_err()
        );
        let steps = vec![PatchStep::Continue, PatchStep::StashPop];
        let resume = RebaseOp::Resume {
            stage: Vec::new(),
            steps: steps.clone(),
        };
        let result = rebase(&stopped.repo, &config::Git::default(), &resume, &[], || ());
        assert!(
            matches!(&result, Err(RebaseFailure::StepFailed { left, .. }) if *left == steps),
            "{result:?}"
        );
        Ok(())
    }

    #[test]
    fn gives_back_a_patchs_steps_where_staging_fails() -> Result<()> {
        let stopped = Conflicting::new()?;
        stopped.git(&["config", "filter.broken.clean", "false"])?;
        stopped.git(&["config", "filter.broken.required", "true"])?;
        let attributes = stopped.dir.path().join(".git/info/attributes");
        std::fs::write(attributes, "file1 filter=broken")?;
        std::fs::write(stopped.dir.path().join("file1"), "changed")?;
        let steps = vec![PatchStep::Continue, PatchStep::StashPop];
        let resume = RebaseOp::Resume {
            stage: vec!["file1".into()],
            steps: steps.clone(),
        };
        let result = rebase(&stopped.repo, &config::Git::default(), &resume, &[], || ());
        assert!(
            matches!(
                &result,
                Err(RebaseFailure::StepFailed { error, left })
                    if *left == steps && error.contains("clean filter 'broken' failed")
            ),
            "{result:?}"
        );
        Ok(())
    }

    #[test]
    fn stops_for_a_patch_that_conflicts_once_its_rebase_is_done() -> Result<()> {
        let stopped = Conflicting::new()?;
        stopped.commit("older\n")?;
        stopped.commit("newer\n")?;
        let patch = stopped.git(&["diff", "--no-color", "HEAD~2", "HEAD~1"])?;
        let resume = RebaseOp::Resume {
            stage: Vec::new(),
            steps: vec![PatchStep::Apply {
                patch: PatchText::Text(patch),
                reverse: false,
            }],
        };
        assert_eq!(
            rebase(&stopped.repo, &config::Git::default(), &resume, &[], || ()),
            Err(RebaseFailure::Conflicts {
                operation: None,
                left: Vec::new(),
            })
        );
        Ok(())
    }

    #[test]
    fn stops_for_a_cherry_pick_that_conflicts_again_once_continued() -> Result<()> {
        let stopped = Conflicting::new()?;
        stopped.git(&["switch", "-q", "-c", "topic"])?;
        stopped.commit("one")?;
        stopped.commit("two")?;
        stopped.git(&["switch", "-q", "main"])?;
        stopped.commit("ours")?;
        assert!(stopped.git(&["cherry-pick", "topic~2..topic"]).is_err());
        std::fs::write(stopped.dir.path().join("file1"), "resolved")?;
        stopped.git(&["add", "file1"])?;
        assert_eq!(
            stopped.step(Operation::CherryPick, OperationStep::Continue),
            conflicts(Operation::CherryPick)
        );
        Ok(())
    }

    #[test]
    fn writes_a_comment_with_the_lines_as_git_has_them() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let git = |args: &[&str]| {
            let output = std::process::Command::new("git")
                .args(["-c", "user.name=a", "-c", "user.email=a@b"])
                .args(args)
                .current_dir(dir.path())
                .output()?;
            anyhow::ensure!(output.status.success(), "git {args:?}");
            anyhow::Ok(())
        };
        git(&["init", "-q"])?;
        std::fs::write(dir.path().join("a"), "1\n2\n3\n4\n5\n")?;
        git(&["add", "."])?;
        git(&["commit", "-q", "-m", "a"])?;
        std::fs::write(dir.path().join("a"), "1\n2\nthree\n4\nfive\n")?;
        let repo = Repo::open(dir.path())?;
        let write = |lines: FileLines| {
            let file = PaneFile {
                path: "a".into(),
                previous_path: None,
                side: DiffSide::Unstaged,
            };
            let on = CommentOn::Changes(vec![(file, lines)]);
            write_comment(&repo, &config::Git::default(), &on, "why".into())
        };
        let added = |line| poorgit_diff::ChangeLine {
            line,
            deleted: false,
        };
        let comment = write(FileLines {
            path: "a".into(),
            changes: vec![added(3)],
            context: vec![4],
        })?;
        assert_eq!(comment.of, "unstaged changes");
        assert_eq!(
            comment.files,
            [CommentedFile {
                path: "a".into(),
                lines: "lines 3-4".into(),
                diff: "@@ -4,1 +3,2 @@\n+three\n 4\n".into(),
            }]
        );
        let stale = write(FileLines {
            path: "a".into(),
            changes: vec![added(1)],
            context: Vec::new(),
        });
        assert!(stale.is_err_and(|error| error.to_string().contains("has changed since")));
        Ok(())
    }

    /// A runner of `repo` with the default config, whose messages go nowhere.
    fn runner(repo: Repo) -> Runner {
        let (channel, _) = mpsc::unbounded_channel();
        Runner {
            commands: repo.commands(),
            repo: Arc::new(Mutex::new(repo)),
            sender: Sender { channel, repo: 0 },
            git: Arc::default(),
            os: Arc::default(),
            agents: Arc::default(),
            background: Background::Dark,
            tab_width: 4,
            wrap_diffs: true,
            renders: Arc::default(),
            limit_commits: true,
            credential_answer: Arc::default(),
            reviewing: Arc::default(),
            forges: Forges::default(),
            state_path: None,
        }
    }

    /// Resolves the conflicts `command` stops for beside an untracked file, changes `file1` to
    /// `fixed`, if given, while poorgit asks whether to continue `operation`, says yes to all it
    /// asks, and gives what it asked and `git status` after.
    async fn continued(
        operation: Operation,
        command: &[&str],
        fixed: Option<&str>,
    ) -> Result<(Vec<String>, String)> {
        let stopped = Conflicting::new()?;
        stopped.git(&["switch", "-q", "-c", "topic"])?;
        stopped.commit("theirs")?;
        stopped.git(&["switch", "-q", "main"])?;
        stopped.commit("ours")?;
        assert!(stopped.git(command).is_err());

        let (channel, mut messages) = mpsc::unbounded_channel();
        let mut runner = Runner {
            sender: Sender { channel, repo: 0 },
            ..runner(Repo::open(stopped.dir.path())?)
        };
        let mut app = App::new("repo".into(), Config::default(), Background::Dark);
        let mut effects = app.update(Message::Rebased {
            op: RebaseOp::Step(operation, OperationStep::Continue),
            result: conflicts(operation),
        });
        app.popup = None;
        let mut asked = Vec::new();
        let mut resolved = false;
        loop {
            for effect in effects.drain(..) {
                runner.run(effect);
            }
            if !resolved && app.operation.is_some() {
                std::fs::write(stopped.dir.path().join("untracked"), "precious")?;
                std::fs::write(stopped.dir.path().join("file1"), "resolved")?;
                runner.run(Effect::Refresh);
                resolved = true;
            }
            if let Some(Popup::Confirm { prompt, .. }) = &app.popup {
                let prompt = prompt.clone();
                if let (true, Some(fixed)) = (asked.is_empty(), fixed) {
                    std::fs::write(stopped.dir.path().join("file1"), fixed)?;
                }
                effects = app.update(Message::Key(Key::parse("<enter>").context("no key")?));
                // It takes keys only once it has been shown for a moment.
                if app.popup.is_none() {
                    asked.push(prompt);
                    continue;
                }
            }
            if resolved && app.operation.is_none() {
                return Ok((asked, stopped.git(&["status", "--porcelain"])?));
            }
            let message = tokio::time::timeout(Duration::from_secs(10), messages.recv());
            let (_, message) = message.await?.context("the runner went away")?;
            effects = app.update(message);
        }
    }

    #[tokio::test]
    async fn continues_without_committing_untracked_files() -> Result<()> {
        let unstaged = "These files have unstaged changes. Stage them and continue?\n\n- file1";
        for (operation, command, go_on) in [
            (
                Operation::Merge,
                ["merge", "topic"],
                "All merge conflicts resolved. Continue the merge?",
            ),
            (
                Operation::Rebase,
                ["rebase", "topic"],
                "All merge conflicts resolved. Continue the rebase?",
            ),
        ] {
            let (asked, status) = continued(operation, &command, None).await?;
            assert_eq!(status.trim(), "?? untracked");
            assert_eq!(asked, [go_on]);

            let (asked, status) = continued(operation, &command, Some("fixed")).await?;
            assert_eq!(status.trim(), "?? untracked");
            assert_eq!(asked, [go_on, unstaged]);
        }
        Ok(())
    }

    #[tokio::test]
    async fn checks_out_over_what_is_in_the_way_once_asked() -> Result<()> {
        let (dir, repo) = repo_with("1\n2\n3\n4\n5\n", "1\n2\n3\n4\n5\n")?;
        let path = dir.path();
        git(path, &["switch", "-q", "-c", "topic"])?;
        std::fs::write(path.join("file1"), "topic\n2\n3\n4\n5\n")?;
        std::fs::write(path.join("local.conf"), "theirs\n")?;
        git(path, &["add", "."])?;
        git(path, &["commit", "-q", "-m", "two"])?;
        git(path, &["switch", "-q", "main"])?;
        std::fs::write(path.join(".git/info/exclude"), "local.conf\n")?;
        std::fs::write(path.join("local.conf"), "mine\n")?;
        std::fs::write(path.join("file1"), "1\n2\n3\n4\nmine\n")?;
        let (channel, mut messages) = mpsc::unbounded_channel();
        let mut runner = Runner {
            sender: Sender { channel, repo: 0 },
            ..runner(repo)
        };
        let checkout = BranchOp::Checkout("topic".into());
        let ignored = DiscardLoss::Ignored(vec!["local.conf".into()]);
        let answered = |stashes| {
            Effect::Checkout(Checkout {
                op: checkout.clone(),
                stashes,
                accepted: vec![ignored.clone()],
            })
        };
        for (effect, expected) in [
            (
                Effect::Branch(checkout.clone()),
                Err(BranchFailure::Losing(vec![ignored.clone()])),
            ),
            (
                answered(false),
                Err(BranchFailure::ChangesInTheWay {
                    accepted: vec![ignored.clone()],
                }),
            ),
            (answered(true), Ok(())),
        ] {
            runner.run(effect);
            let message = tokio::time::timeout(Duration::from_secs(10), messages.recv());
            let (_, message) = message.await?.context("the runner went away")?;
            assert!(
                matches!(&message, Message::BranchDone { op, result } if *op == checkout && *result == expected),
                "{message:?}"
            );
        }
        assert_eq!(
            std::fs::read_to_string(path.join("file1"))?,
            "topic\n2\n3\n4\nmine\n"
        );
        assert_eq!(git(path, &["stash", "list"])?, "");
        Ok(())
    }

    #[tokio::test]
    async fn tells_of_a_state_it_cannot_save() -> Result<()> {
        let (dir, repo) = repo_with("one\n", "one")?;
        let (channel, mut messages) = mpsc::unbounded_channel();
        let mut runner = Runner {
            sender: Sender { channel, repo: 0 },
            state_path: Some(dir.path().join("file1").join("state.yml")),
            ..runner(repo)
        };
        runner.run(Effect::RememberCommandLog { hidden: true });
        let message = tokio::time::timeout(Duration::from_secs(10), messages.recv());
        let (_, message) = message.await?.context("the runner went away")?;
        assert!(
            matches!(&message, Message::Notice(notice) if notice.contains("state.yml")),
            "{message:?}"
        );
        Ok(())
    }

    #[tokio::test]
    async fn wraps_a_branchs_log_whether_or_not_diffs_wrap() -> Result<()> {
        let long = "word ".repeat(50);
        let (dir, repo) = repo_with("one\n", &long)?;
        git(dir.path(), &["commit", "-q", "--allow-empty", "-m", &long])?;
        let (channel, mut messages) = mpsc::unbounded_channel();
        let mut runner = Runner {
            sender: Sender { channel, repo: 0 },
            wrap_diffs: false,
            ..runner(repo)
        };
        for (source, path, wraps) in [
            (
                Source::Log {
                    branch: "main".into(),
                    header: None,
                },
                "",
                true,
            ),
            (Source::Side(DiffSide::Unstaged), "file1", false),
        ] {
            let request = DiffRequest {
                path: path.into(),
                paths: [path.into()].into(),
                source,
                renderer: None,
                columns: 40,
                rows: 20,
                context: 3,
                ignore_whitespace: false,
            };
            runner.run(Effect::Render {
                pane: PaneId::Main,
                request: request.clone(),
                rows_wanted: usize::MAX,
            });
            let mut wrapped = false;
            loop {
                let message = tokio::time::timeout(Duration::from_secs(10), messages.recv());
                let (_, message) = message.await?.context("the runner went away")?;
                if let Message::Rendered {
                    request: of,
                    update,
                    ..
                } = message
                    && of == request
                {
                    let update = update.map_err(anyhow::Error::msg)?;
                    wrapped |= update.rows.iter().any(|row| row.height() > 1);
                    if update.done {
                        break;
                    }
                }
            }
            assert_eq!(wrapped, wraps, "{:?}", request.source);
        }
        Ok(())
    }

    #[test]
    fn copies_with_the_configured_command() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let copied = dir.path().join("copied");
        let os = config::Os {
            copy_to_clipboard_cmd: format!("printf %s {{{{text}}}} > {}", copied.display()),
            ..config::Os::default()
        };
        copy_to_clipboard(&os, "a \"patch\" of $HOME\n")?;
        assert_eq!(std::fs::read_to_string(copied)?, "a \"patch\" of $HOME\n");
        Ok(())
    }

    #[test]
    fn says_which_commits_need_the_terminal_to_sign() -> Result<()> {
        let (dir, repo) = repo_with("one\n", "two\n")?;
        let runner = Arc::new(runner(repo));
        let terminal = |signs: &str| -> Result<bool> {
            git(dir.path(), &["config", "commit.gpgSign", signs])?;
            let (done, answer) = std::sync::mpsc::channel();
            let runner = runner.clone();
            std::thread::spawn(move || {
                let needs = runner
                    .commit_command(&Effect::Amend)
                    .map(|(_, needs)| needs);
                // The test may have given up waiting.
                done.send(needs).ok();
            });
            answer
                .recv_timeout(Duration::from_secs(10))
                .context("asking whether the commit signs hung")?
        };
        assert!(!terminal("false")?);
        assert!(terminal("true")?);
        Ok(())
    }

    #[test]
    fn refuses_rebases_that_commit_partway_where_git_signs_in_the_terminal() -> Result<()> {
        let (dir, repo) = repo_with("one\n", "two\n")?;
        git(dir.path(), &["commit", "-q", "-am", "two"])?;
        git(dir.path(), &["config", "commit.gpgSign", "true"])?;
        // Signing fails at once, whatever key the user's own config signs with.
        git(dir.path(), &["config", "gpg.format", "openpgp"])?;
        git(dir.path(), &["config", "gpg.program", "false"])?;
        let base = git(dir.path(), &["rev-parse", "HEAD~1"])?.trim().to_owned();
        let stop = RebaseStop {
            base: Some(base),
            edit: TodoEdit::Break(Vec::new()),
        };
        let reword = RebaseOp::Reword {
            hash: repo.head_hash()?,
            stop: stop.clone(),
            summary: "reworded".into(),
            description: String::new(),
        };
        let discard = RebaseOp::DiscardFromCommit {
            hash: repo.head_hash()?,
            stop,
            paths: vec!["file1".into()],
        };
        let refused = Err(RebaseFailure::Failed(DISABLED_FOR_GPG.to_owned()));
        assert_eq!(
            rebase(&repo, &config::Git::default(), &discard, &[], || ()),
            refused
        );
        assert_eq!(
            rebase(&repo, &config::Git::default(), &reword, &[], || ()),
            refused
        );
        let override_gpg = config::Git {
            override_gpg: true,
            ..config::Git::default()
        };
        assert_ne!(
            rebase(&repo, &override_gpg, &reword, &[], || ()),
            refused,
            "with git.overrideGpg, git is left to sign it"
        );
        Ok(())
    }

    #[test]
    fn starts_discarding_from_a_commit_once_it_loses_only_what_is_accepted() -> Result<()> {
        let (dir, repo) = repo_with("one\n", "two\n")?;
        git(dir.path(), &["config", "commit.gpgSign", "false"])?;
        git(dir.path(), &["commit", "-q", "-am", "two"])?;
        let base = git(dir.path(), &["rev-parse", "HEAD~1"])?.trim().to_owned();
        std::fs::write(dir.path().join("ignored"), "")?;
        git(dir.path(), &["add", "ignored"])?;
        git(dir.path(), &["commit", "-q", "-m", "added"])?;
        let hash = repo.head_hash()?;
        git(dir.path(), &["rm", "-q", "ignored"])?;
        git(dir.path(), &["commit", "-q", "-m", "deleted"])?;
        std::fs::write(dir.path().join("ignored"), "")?;
        std::fs::write(dir.path().join(".git/info/exclude"), "ignored")?;
        let losses = vec![DiscardLoss::Ignored(vec!["ignored".into()])];
        let discard = |accepted: &[DiscardLoss]| {
            let mut started = false;
            let op = RebaseOp::DiscardFromCommit {
                hash: hash.clone(),
                stop: RebaseStop {
                    base: Some(base.clone()),
                    edit: TodoEdit::Break(Vec::new()),
                },
                paths: vec!["ignored".into()],
            };
            let result = rebase(&repo, &config::Git::default(), &op, accepted, || {
                started = true
            });
            (result, started)
        };
        let would_lose = Err(RebaseFailure::WouldLose(losses.clone()));
        assert_eq!(discard(&[]), (would_lose, false));
        assert!(discard(&losses).1);
        Ok(())
    }

    #[test]
    fn finds_what_each_rebase_would_lose() -> Result<()> {
        let (dir, repo) = repo_with("one\n", "one\n")?;
        let path = dir.path();
        std::fs::write(path.join(".env"), "tracked\n")?;
        git(path, &["add", ".env"])?;
        git(path, &["commit", "-q", "-m", "tracked"])?;
        let base = Some(repo.head_hash()?);
        git(path, &["rm", "-q", "--cached", ".env"])?;
        git(path, &["commit", "-q", "-m", "ignored"])?;
        std::fs::write(path.join(".git/info/exclude"), ".env\n")?;
        let hash = repo.head_hash()?;
        std::fs::write(path.join("file1"), "staged\n")?;
        git(path, &["add", "file1"])?;
        std::fs::write(path.join("file1"), "two\n")?;
        let ignored = DiscardLoss::Ignored(vec![".env".into()]);
        let staged = DiscardLoss::Staged(vec!["file1".into()]);
        let edit = TodoEdit::Break(Vec::new());
        let stop = RebaseStop {
            base: base.clone(),
            edit: edit.clone(),
        };
        let (summary, description) = (String::new(), String::new());
        let amend_attribute = |target| RebaseOp::AmendAttribute {
            target,
            attribute: poorgit_git::AuthorChange::Reset,
        };
        let patch = |op| RebaseOp::Patch {
            patch: CustomPatch::new(hash.clone(), true),
            op,
        };
        let into_branch = IntoBranch {
            base: base.clone(),
            head: hash.clone(),
        };
        let create_amend = |with_changes, moves: bool| RebaseOp::CreateAmend {
            hash: hash.clone(),
            original_subject: String::new(),
            summary: summary.clone(),
            description: description.clone(),
            with_changes,
            into_branch: moves.then(|| into_branch.clone()),
        };
        let stashing = [
            RebaseOp::Start {
                base: base.clone(),
                edit: edit.clone(),
            },
            RebaseOp::Move {
                base: base.clone(),
                edit,
                down: true,
                by: 1,
            },
            RebaseOp::Reword {
                hash: hash.clone(),
                stop: stop.clone(),
                summary: summary.clone(),
                description: description.clone(),
            },
            RebaseOp::RewordInEditor {
                base: base.clone(),
                hash: hash.clone(),
            },
            RebaseOp::Autosquash(None),
            RebaseOp::Autosquash(Some(hash.clone())),
            amend_attribute(AmendTarget::Range {
                base: base.clone(),
                hashes: Vec::new(),
            }),
            patch(PatchOp::Remove(stop.clone())),
            patch(PatchOp::IntoIndex {
                stop,
                stash: Some("stash".into()),
            }),
            create_amend(false, true),
        ];
        for op in stashing {
            let losses = [ignored.clone(), staged.clone()];
            assert_eq!(rebase_losses(&repo, &op)?, losses, "{op:?}");
        }
        let committing = [
            RebaseOp::AmendTo {
                base: base.clone(),
                hash: hash.clone(),
            },
            RebaseOp::CreateFixup {
                hash: hash.clone(),
                into_branch: Some(into_branch.clone()),
            },
            create_amend(true, true),
            RebaseOp::CherryPick {
                hashes: base.iter().cloned().collect(),
                stash: None,
            },
            RebaseOp::Revert {
                hashes: vec![hash.clone()],
                stash: None,
            },
        ];
        for op in committing {
            assert_eq!(
                rebase_losses(&repo, &op)?,
                std::slice::from_ref(&ignored),
                "{op:?}"
            );
        }
        for op in [
            RebaseOp::RewordHead {
                hash: hash.clone(),
                summary: summary.clone(),
                description: description.clone(),
            },
            RebaseOp::ChangeTodos(Vec::new()),
            RebaseOp::CreateFixup {
                hash: hash.clone(),
                into_branch: None,
            },
            amend_attribute(AmendTarget::Head(hash.clone())),
            patch(PatchOp::Apply {
                reverse: false,
                stage: Vec::new(),
            }),
            create_amend(false, false),
            create_amend(true, false),
        ] {
            assert_eq!(rebase_losses(&repo, &op)?, [], "{op:?}");
        }
        Ok(())
    }

    #[test]
    fn keeps_staged_changes_around_a_paste_or_revert() -> Result<()> {
        for reverts in [false, true] {
            let (dir, repo) = repo_with("one\n", "one\n")?;
            let path = dir.path();
            git(path, &["config", "user.name", "poorgit"])?;
            git(path, &["config", "user.email", "poorgit@example.com"])?;
            git(path, &["config", "commit.gpgSign", "false"])?;
            std::fs::write(path.join("file2"), "two\n")?;
            git(path, &["add", "."])?;
            git(path, &["commit", "-q", "-m", "two"])?;
            let hashes = vec![repo.head_hash()?];
            if !reverts {
                git(path, &["reset", "-q", "--hard", "HEAD~1"])?;
            }
            std::fs::write(path.join("file1"), "staged\n")?;
            git(path, &["add", "."])?;
            std::fs::write(path.join("file1"), "changed since\n")?;
            let stash = Some("stash".to_owned());
            let op = if reverts {
                RebaseOp::Revert { hashes, stash }
            } else {
                RebaseOp::CherryPick { hashes, stash }
            };
            assert_eq!(
                rebase(&repo, &config::Git::default(), &op, &[], || ()),
                Ok(())
            );
            assert_eq!(git(path, &["show", ":file1"])?, "staged\n");
            let on_disk = std::fs::read_to_string(path.join("file1"))?;
            assert_eq!(on_disk, "changed since\n");
            assert_eq!(path.join("file2").exists(), !reverts);
        }
        Ok(())
    }

    #[test]
    fn pastes_beside_what_is_staged() -> Result<()> {
        // The last would only be in the stash.
        for (staged, on_disk, is_kept) in [
            ("staged", "staged", false),
            ("staged", "staged\nand more", false),
            ("staged", "changed since", true),
        ] {
            let lines =
                |first: &str, third: &str| format!("{first}\n2\n{third}\n4\n5\n6\n7\n8\n9\n");
            let (dir, repo) = repo_with(&lines("1", "3"), &lines("1", "3"))?;
            let path = dir.path();
            git(path, &["config", "user.name", "poorgit"])?;
            git(path, &["config", "user.email", "poorgit@example.com"])?;
            git(path, &["config", "commit.gpgSign", "false"])?;
            std::fs::write(path.join("file1"), lines("pasted", "3"))?;
            git(path, &["commit", "-q", "-a", "-m", "two"])?;
            let hashes = vec![repo.head_hash()?];
            git(path, &["reset", "-q", "--hard", "HEAD~1"])?;
            std::fs::write(path.join("file1"), lines("1", staged))?;
            git(path, &["add", "."])?;
            std::fs::write(path.join("file1"), lines("1", on_disk))?;
            let stash = Some("stash".to_owned());
            let op = RebaseOp::CherryPick { hashes, stash };
            let result = rebase(&repo, &config::Git::default(), &op, &[], || ());
            assert_eq!(result.is_err(), is_kept, "{on_disk}: {result:?}");
            assert!(
                matches!(result, Ok(()) | Err(RebaseFailure::NotPutBack(_))),
                "{on_disk}: {result:?}"
            );
            assert_eq!(git(path, &["log", "-1", "--format=%s"])?, "two\n");
            let merged = std::fs::read_to_string(path.join("file1"))?;
            assert_eq!(merged, lines("pasted", on_disk));
            assert_eq!(
                git(path, &["stash", "list"])?.lines().count(),
                usize::from(is_kept)
            );
        }
        Ok(())
    }

    fn added(line: u32) -> ChangeLine {
        ChangeLine {
            line,
            deleted: false,
        }
    }

    fn deleted(line: u32) -> ChangeLine {
        ChangeLine {
            line,
            deleted: true,
        }
    }

    fn file(path: &str, side: DiffSide, lines: Vec<ChangeLine>) -> SelectedLines {
        SelectedLines {
            file: PaneFile {
                path: path.into(),
                previous_path: None,
                side,
            },
            lines,
        }
    }

    const TEN: &str = "one\ntwo\nthree\nfour\nfive\nsix\nseven\neight\nnine\nten\n";

    #[tokio::test(start_paused = true)]
    async fn fetches_at_startup_then_at_the_interval() {
        let period = Duration::from_secs(60);
        let repo = Path::new("repo");
        let started = Instant::now();
        let mut timer = FetchTimer::new(period);
        timer.tick(repo).await;
        assert_eq!(started.elapsed(), Duration::ZERO);
        timer.tick(repo).await;
        assert_eq!(started.elapsed(), period);
    }

    #[tokio::test(start_paused = true)]
    async fn fetches_a_repository_opened_unless_it_just_was() {
        let period = Duration::from_secs(60);
        let (repo, submodule) = (Path::new("repo"), Path::new("repo/submodule"));
        let started = Instant::now();
        let mut timer = FetchTimer::new(period);
        timer.tick(repo).await;

        tokio::time::advance(Duration::from_secs(20)).await;
        timer.opened(submodule);
        timer.tick(submodule).await;
        assert_eq!(started.elapsed(), Duration::from_secs(20));

        tokio::time::advance(Duration::from_secs(10)).await;
        timer.opened(repo);
        timer.tick(repo).await;
        assert_eq!(
            started.elapsed(),
            Duration::from_secs(80),
            "an interval after the last fetch"
        );
    }

    #[test]
    fn tells_messages_about_a_repository_left_from_the_one_open() -> Result<()> {
        let (channel, mut receiver) = mpsc::unbounded_channel();
        let left = Sender { channel, repo: 0 };
        let open = left.next();
        send(&left, Message::Refresh);
        send(&open, Message::Refresh);
        let repos: Vec<u64> = std::iter::from_fn(|| receiver.try_recv().ok())
            .map(|(repo, _)| repo)
            .collect();
        assert_eq!(repos, [0, 1]);
        assert_eq!(open.repo, 1, "the loop keeps the second");
        Ok(())
    }

    #[test]
    fn stages_a_line_then_a_hunk() -> Result<()> {
        let after = "one\ntwo\nADD1\nADD2\nthree\nfour\nfive\nsix\nseven\neight\nNINE\nten\n";
        let (dir, repo) = repo_with(TEN, after)?;
        let git_config = config::Git::default();
        stage(
            &repo,
            &git_config,
            &[file("file1", DiffSide::Unstaged, vec![added(3)])],
        )?;
        assert_eq!(
            git(dir.path(), &["show", ":file1"])?,
            "one\ntwo\nADD1\nthree\nfour\nfive\nsix\nseven\neight\nnine\nten\n"
        );
        stage(
            &repo,
            &git_config,
            &[file(
                "file1",
                DiffSide::Unstaged,
                vec![deleted(10), added(11)],
            )],
        )?;
        assert_eq!(
            git(dir.path(), &["show", ":file1"])?,
            "one\ntwo\nADD1\nthree\nfour\nfive\nsix\nseven\neight\nNINE\nten\n"
        );
        Ok(())
    }

    #[test]
    fn unstages_a_line() -> Result<()> {
        let after = "one\ntwo\nADD1\nADD2\nthree\nfour\nfive\nsix\nseven\neight\nnine\nten\n";
        let (dir, repo) = repo_with(TEN, after)?;
        git(dir.path(), &["add", "file1"])?;
        stage(
            &repo,
            &config::Git::default(),
            &[file("file1", DiffSide::Staged, vec![added(4)])],
        )?;
        assert_eq!(
            git(dir.path(), &["show", ":file1"])?,
            "one\ntwo\nADD1\nthree\nfour\nfive\nsix\nseven\neight\nnine\nten\n"
        );
        Ok(())
    }

    #[test]
    fn stages_and_unstages_a_line_that_ends_in_a_carriage_return() -> Result<()> {
        let (dir, repo) = repo_with("one\r\ntwo\r\n", "one\r\nADD1\r\nADD2\r\ntwo\r\n")?;
        let git_config = config::Git::default();
        for (side, index) in [
            (DiffSide::Unstaged, "one\r\nADD1\r\ntwo\r\n"),
            (DiffSide::Staged, "one\r\ntwo\r\n"),
        ] {
            stage(&repo, &git_config, &[file("file1", side, vec![added(2)])])?;
            assert_eq!(git(dir.path(), &["show", ":file1"])?, index);
        }
        Ok(())
    }

    #[test]
    fn stages_part_of_a_block_of_changes() -> Result<()> {
        let before = "a\nold1\nold2\nold3\nz\n";
        let after = "a\nnew1\nnew2\nnew3\nz\n";
        for (name, lines, index) in [
            (
                "first lines",
                vec![deleted(2), added(2)],
                "a\nnew1\nold2\nold3\nz\n",
            ),
            (
                "middle lines",
                vec![deleted(3), added(3)],
                "a\nold1\nnew2\nold3\nz\n",
            ),
            (
                "last lines",
                vec![deleted(4), added(4)],
                "a\nold1\nold2\nnew3\nz\n",
            ),
        ] {
            let (dir, repo) = repo_with(before, after)?;
            stage(
                &repo,
                &config::Git::default(),
                &[file("file1", DiffSide::Unstaged, lines)],
            )?;
            assert_eq!(git(dir.path(), &["show", ":file1"])?, index, "{name}");
        }
        Ok(())
    }

    #[test]
    fn stages_and_unstages_every_line_of_a_new_file_as_the_file() -> Result<()> {
        let (dir, repo) = repo_with(TEN, TEN)?;
        std::fs::write(dir.path().join("new"), "a\nb\n")?;
        let git_config = config::Git::default();
        let every_line = vec![added(1), added(2)];
        stage(
            &repo,
            &git_config,
            &[file("new", DiffSide::Untracked, every_line.clone())],
        )?;
        assert_eq!(git(dir.path(), &["status", "--short"])?, "A  new\n");
        stage(
            &repo,
            &git_config,
            &[file("new", DiffSide::Staged, every_line)],
        )?;
        assert_eq!(
            git(dir.path(), &["status", "--short"])?,
            "?? new\n",
            "untracked again, rather than empty in the index"
        );
        Ok(())
    }

    #[test]
    fn stages_part_of_a_new_file() -> Result<()> {
        let (dir, repo) = repo_with(TEN, TEN)?;
        std::fs::write(dir.path().join("new"), "a\nb\nc\n")?;
        stage(
            &repo,
            &config::Git::default(),
            &[file("new", DiffSide::Untracked, vec![added(1)])],
        )?;
        assert_eq!(git(dir.path(), &["show", ":new"])?, "a\n");
        Ok(())
    }

    #[test]
    fn stages_nothing_when_a_files_lines_are_gone() -> Result<()> {
        let (dir, repo) = repo_with(
            TEN,
            "ONE\ntwo\nthree\nfour\nfive\nsix\nseven\neight\nnine\nten\n",
        )?;
        let error = stage(
            &repo,
            &config::Git::default(),
            &[
                file("file1", DiffSide::Unstaged, vec![added(1)]),
                file("file1", DiffSide::Unstaged, vec![added(9)]),
            ],
        )
        .err()
        .map(|error| error.to_string());
        assert_eq!(
            error.as_deref(),
            Some("file1 has changed since its diff was shown")
        );
        assert_eq!(
            git(dir.path(), &["show", ":file1"])?,
            TEN,
            "the first left alone too"
        );
        Ok(())
    }

    /// Discards the lines of `files`, as confirmed if it is to `ask`.
    fn discard_lines(repo: &Repo, files: Vec<SelectedLines>, ask: bool) -> Result<()> {
        let op = DiscardOp::Lines { files, ask };
        let git_config = config::Git::default();
        let losses = discard(repo, &git_config, &op, &[], || ())?;
        assert_eq!(losses.is_empty(), !ask);
        if ask {
            assert_eq!(discard(repo, &git_config, &op, &losses, || ())?, []);
        }
        Ok(())
    }

    #[test]
    fn discards_a_line_then_a_hunk_and_leaves_the_index() -> Result<()> {
        let staged = "one\nSTAGED\ntwo\nthree\nfour\nfive\nsix\nseven\n";
        let (dir, repo) = repo_with("one\ntwo\nthree\nfour\nfive\nsix\nseven\n", staged)?;
        git(dir.path(), &["add", "file1"])?;
        let on_disk = dir.path().join("file1");
        std::fs::write(
            &on_disk,
            "one\nSTAGED\ntwo\nADD1\nADD2\nthree\nfour\nfive\nsix\nSEVEN\n",
        )?;
        discard_lines(
            &repo,
            vec![file("file1", DiffSide::Unstaged, vec![added(4)])],
            true,
        )?;
        assert_eq!(
            std::fs::read_to_string(&on_disk)?,
            "one\nSTAGED\ntwo\nADD2\nthree\nfour\nfive\nsix\nSEVEN\n"
        );
        discard_lines(
            &repo,
            vec![file(
                "file1",
                DiffSide::Unstaged,
                vec![deleted(8), added(9)],
            )],
            false,
        )?;
        assert_eq!(
            std::fs::read_to_string(&on_disk)?,
            "one\nSTAGED\ntwo\nADD2\nthree\nfour\nfive\nsix\nseven\n"
        );
        assert_eq!(git(dir.path(), &["show", ":file1"])?, staged);
        Ok(())
    }

    #[test]
    fn discards_every_line_of_a_file_as_the_file() -> Result<()> {
        use std::os::unix::fs::PermissionsExt as _;

        let two = vec![added(1), added(2)];
        for (script, path, side, lines) in [
            (
                "printf 'a\\nb\\n' > new",
                "new",
                DiffSide::Untracked,
                two.clone(),
            ),
            (
                "printf 'a\\nb\\n' > new; git add -N new",
                "new",
                DiffSide::Unstaged,
                two.clone(),
            ),
            (
                "rm file1",
                "file1",
                DiffSide::Unstaged,
                vec![deleted(1), deleted(2)],
            ),
            // Not as the patch of a new file, which would delete it.
            (
                "printf 'a\\nb\\n' > empty",
                "empty",
                DiffSide::Unstaged,
                two,
            ),
        ] {
            let (dir, repo) = repo_with("one\ntwo\n", "one\ntwo\n")?;
            let sh = |script: &str| -> Result<()> {
                let status = std::process::Command::new("sh")
                    .args(["-ec", script])
                    .current_dir(dir.path())
                    .envs(poorgit_git::test_support::ISOLATED)
                    .status()?;
                anyhow::ensure!(status.success(), "{script} failed");
                Ok(())
            };
            sh("chmod +x file1; : > empty; git add .; git commit -qm two")?;
            sh(script)?;
            discard_lines(&repo, vec![file(path, side, lines)], true)?;
            assert_eq!(git(dir.path(), &["status", "--short"])?, "", "{script}");
            assert!(!dir.path().join("new").exists(), "{script}");
            let mode = std::fs::metadata(dir.path().join("file1"))?.permissions();
            assert_eq!(mode.mode() & 0o111, 0o111, "{script}");
        }
        Ok(())
    }

    #[test]
    fn discards_part_of_new_and_deleted_files() -> Result<()> {
        let (dir, repo) = repo_with("one\ntwo\nthree\n", "")?;
        std::fs::remove_file(dir.path().join("file1"))?;
        std::fs::write(dir.path().join("new"), "a\nb\nc\n")?;
        discard_lines(
            &repo,
            vec![
                file("file1", DiffSide::Unstaged, vec![deleted(2)]),
                file("new", DiffSide::Untracked, vec![added(2)]),
            ],
            true,
        )?;
        let read = |name| std::fs::read_to_string(dir.path().join(name));
        assert_eq!(read("file1")?, "two\n");
        assert_eq!(read("new")?, "a\nc\n");
        Ok(())
    }

    #[test]
    fn puts_back_what_there_was_whatever_the_whitespace() -> Result<()> {
        let before = "one\r\ntwo  \r\nthree\r\n";
        let (dir, repo) = repo_with(before, "one\r\nTWO\r\nthree\r\n")?;
        git(dir.path(), &["config", "apply.whitespace", "fix"])?;
        let lines = vec![deleted(2), added(2)];
        discard_lines(&repo, vec![file("file1", DiffSide::Unstaged, lines)], true)?;
        assert_eq!(std::fs::read_to_string(dir.path().join("file1"))?, before);
        Ok(())
    }

    #[test]
    fn discards_nothing_that_wasnt_asked_about() -> Result<()> {
        let (dir, repo) = repo_with("one\ntwo\n", "one\nTWO\n")?;
        let new = dir.path().join("new");
        std::fs::write(&new, "a\n")?;
        let git_config = config::Git::default();
        let op = DiscardOp::Lines {
            files: vec![
                file("file1", DiffSide::Unstaged, vec![deleted(2), added(2)]),
                file("new", DiffSide::Untracked, vec![added(1)]),
            ],
            ask: true,
        };
        let losses = discard(&repo, &git_config, &op, &[], || ())?;
        assert!(
            matches!(&losses[..], [DiscardLoss::Lines { paths, .. }] if paths == &["file1", "new"])
        );
        std::fs::write(&new, "b\n")?;
        let error = discard(&repo, &git_config, &op, &losses, || ())
            .err()
            .map(|error| error.to_string());
        assert_eq!(
            error.as_deref(),
            Some(
                "The changes are different from those you were asked about. Nothing was discarded."
            )
        );
        assert_eq!(std::fs::read_to_string(&new)?, "b\n");
        let file1 = std::fs::read_to_string(dir.path().join("file1"))?;
        assert_eq!(file1, "one\nTWO\n", "the file that hasn't changed too");
        Ok(())
    }

    #[test]
    fn refuses_to_discard_the_lines_of_a_submodule() -> Result<()> {
        let (dir, repo) = repo_with("one\n", "one\n")?;
        let commit = ["commit", "-q", "--allow-empty", "-m", "inner"];
        let inner = dir.path().join("inner");
        git(dir.path(), &["init", "-q", "inner"])?;
        git(&inner, &commit)?;
        git(dir.path(), &["add", "inner"])?;
        git(&inner, &commit)?;
        let checked_out = git(&inner, &["rev-parse", "HEAD"])?;
        let lines = vec![deleted(1), added(1)];
        let files = vec![file("inner", DiffSide::Unstaged, lines)];
        let error = discard_lines(&repo, files, true).err();
        assert!(error.is_some_and(|error| error.to_string().contains("is a submodule")));
        assert_eq!(git(&inner, &["rev-parse", "HEAD"])?, checked_out);
        Ok(())
    }

    /// The fork's stand-in for an `entityPatchCommand`: it prints the patch it is asked for,
    /// written for an index with none of file1's changes or all of its `early` entity's, and
    /// records what it was asked for in `calls`.
    const ENTITY_PATCH_SCRIPT: &str = r#"#!/bin/sh
printf '%s|%s|%s|%s|%s\n' "$1" "$2" "$3" "$4" "$5" >> "$(dirname "$0")/calls"
case "$1|$3" in
'file2::fn::all|false')
printf '%s\n' 'diff --git a/file2 b/file2' '--- a/file2' '+++ b/file2' '@@ -0,0 +1,2 @@' '+a' '+b'
exit 0 ;;
'file2::fn::all|true')
printf '%s\n' 'diff --git a/file2 b/file2' '--- a/file2' '+++ b/file2' '@@ -1,2 +0,0 @@' '-a' '-b'
exit 0 ;;
esac
echo "diff --git a/file1 b/file1"
echo "--- a/file1"
echo "+++ b/file1"
case "$1|$2|$3" in
'file1::fn::early;1||false' | 'file1::fn::early;1|1 2|false') cat <<'PATCH'
@@ -2,4 +2,4 @@
 two
-three
-four
+THREE
+FOUR
 five
PATCH
;;
'file1::fn::early;1|1|false') cat <<'PATCH'
@@ -2,3 +2,3 @@
 two
-three
+THREE
 four
PATCH
;;
'file1::fn::early;1||true') cat <<'PATCH'
@@ -2,4 +2,4 @@
 two
-THREE
-FOUR
+three
+four
 five
PATCH
;;
'file1::fn::early;1|1|true') cat <<'PATCH'
@@ -2,3 +2,3 @@
 two
-THREE
+three
 FOUR
PATCH
;;
'file1::fn::late||false') cat <<'PATCH'
@@ -8,3 +8,3 @@
 eight
-nine
+NINE
 ten
PATCH
echo "warning: usesIntroduced: NINE is used by nothing staged" >&2
echo "not a warning" >&2
;;
*) echo "no patch for $1|$2|$3" >&2; exit 1 ;;
esac
"#;

    const AFTER: &str = "one\ntwo\nTHREE\nFOUR\nfive\nsix\nseven\neight\nNINE\nten\n";

    /// The stand-in's directory, and the git config with a renderer that runs it.
    fn entity_patcher() -> Result<(tempfile::TempDir, config::Git)> {
        let dir = tempfile::tempdir()?;
        let script = dir.path().join("entity-patch.sh");
        std::fs::write(&script, ENTITY_PATCH_SCRIPT)?;
        let renderer = config::DiffRenderer {
            command: "cat".into(),
            entity_patch_command: format!(
                "sh {} {{{{ entity }}}} \"{{{{ units }}}}\" {{{{ staged }}}} {{{{ path }}}} \
                 {{{{ oldPath }}}}",
                script.display()
            ),
            ..config::DiffRenderer::default()
        };
        let git = config::Git {
            diff_renderers: vec![renderer],
            ..config::Git::default()
        };
        Ok((dir, git))
    }

    fn calls(dir: &tempfile::TempDir) -> Result<String> {
        Ok(std::fs::read_to_string(dir.path().join("calls"))?)
    }

    fn entity(file: PaneFile, entity: &str, units: &[u32]) -> EntityStaging {
        EntityStaging {
            file,
            entity: entity.into(),
            units: units.to_vec(),
        }
    }

    fn file1(side: DiffSide) -> PaneFile {
        PaneFile {
            path: "file1".into(),
            previous_path: None,
            side,
        }
    }

    #[test]
    fn stages_an_entity_and_gives_its_warnings() -> Result<()> {
        let (patcher, git_config) = entity_patcher()?;
        let (dir, repo) = repo_with(TEN, AFTER)?;
        let staging = entity(file1(DiffSide::Unstaged), "file1::fn::late", &[]);
        let warnings = stage_entities(&repo, &git_config, 0, &[staging])?;
        assert_eq!(warnings, ["usesIntroduced: NINE is used by nothing staged"]);
        assert_eq!(
            git(dir.path(), &["show", ":file1"])?,
            "one\ntwo\nthree\nfour\nfive\nsix\nseven\neight\nNINE\nten\n"
        );
        assert_eq!(calls(&patcher)?, "file1::fn::late||false|file1|\n");
        Ok(())
    }

    #[test]
    fn stages_change_units() -> Result<()> {
        for (units, index) in [
            (
                &[1][..],
                "one\ntwo\nTHREE\nfour\nfive\nsix\nseven\neight\nnine\nten\n",
            ),
            (
                &[1, 2],
                "one\ntwo\nTHREE\nFOUR\nfive\nsix\nseven\neight\nnine\nten\n",
            ),
        ] {
            let (patcher, git_config) = entity_patcher()?;
            let (dir, repo) = repo_with(TEN, AFTER)?;
            let staging = entity(file1(DiffSide::Unstaged), "file1::fn::early;1", units);
            stage_entities(&repo, &git_config, 0, &[staging])?;
            assert_eq!(git(dir.path(), &["show", ":file1"])?, index, "{units:?}");
            let units: Vec<String> = units.iter().map(u32::to_string).collect();
            assert_eq!(
                calls(&patcher)?,
                format!("file1::fn::early;1|{}|false|file1|\n", units.join(" "))
            );
        }
        Ok(())
    }

    #[test]
    fn unstages_a_unit_or_an_entity() -> Result<()> {
        for (units, index) in [
            (
                &[1][..],
                "one\ntwo\nthree\nFOUR\nfive\nsix\nseven\neight\nnine\nten\n",
            ),
            (&[], TEN),
        ] {
            let (_patcher, git_config) = entity_patcher()?;
            let (dir, repo) = repo_with(TEN, AFTER)?;
            std::fs::write(
                dir.path().join("file1"),
                "one\ntwo\nTHREE\nFOUR\nfive\nsix\nseven\neight\nnine\nten\n",
            )?;
            git(dir.path(), &["add", "file1"])?;
            std::fs::write(dir.path().join("file1"), AFTER)?;
            let staging = entity(file1(DiffSide::Staged), "file1::fn::early;1", units);
            stage_entities(&repo, &git_config, 0, &[staging])?;
            assert_eq!(git(dir.path(), &["show", ":file1"])?, index, "{units:?}");
        }
        Ok(())
    }

    #[test]
    fn reports_a_failing_entity_patch_command_and_stages_nothing() -> Result<()> {
        let (_patcher, git_config) = entity_patcher()?;
        let (dir, repo) = repo_with(TEN, AFTER)?;
        let staging = entity(file1(DiffSide::Unstaged), "file1::fn::late", &[1]);
        let error = stage_entities(&repo, &git_config, 0, &[staging])
            .map_or_else(|error| format!("{error:#}"), |_| "no error".into());
        assert_eq!(
            error,
            "The entityPatchCommand failed: no patch for file1::fn::late|1|false"
        );
        assert_eq!(git(dir.path(), &["show", ":file1"])?, TEN);
        Ok(())
    }

    #[test]
    fn stages_and_unstages_an_entity_that_is_all_of_a_new_file_as_the_file() -> Result<()> {
        let (_patcher, git_config) = entity_patcher()?;
        let (dir, repo) = repo_with(TEN, TEN)?;
        std::fs::write(dir.path().join("file2"), "a\nb\n")?;
        let file2 = |side| PaneFile {
            path: "file2".into(),
            previous_path: None,
            side,
        };
        let staging = entity(file2(DiffSide::Untracked), "file2::fn::all", &[]);
        stage_entities(&repo, &git_config, 0, &[staging])?;
        assert_eq!(git(dir.path(), &["status", "--short"])?, "A  file2\n");
        let staging = entity(file2(DiffSide::Staged), "file2::fn::all", &[]);
        stage_entities(&repo, &git_config, 0, &[staging])?;
        assert_eq!(
            git(dir.path(), &["status", "--short"])?,
            "?? file2\n",
            "untracked again, not an empty file in the index"
        );
        Ok(())
    }
}

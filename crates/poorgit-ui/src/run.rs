use std::collections::{HashMap, VecDeque};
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
use poorgit_config::{self as config, AppState, Background};
use poorgit_core::{Command, CommitOp, Event as CoreEvent, FetchTimes, Session, Settings};
use poorgit_git::bstr::ByteSlice;
use poorgit_git::{Commands, GitCommand, Repo};
use poorgit_hosting::forge::Forges;
use poorgit_hosting::pull_request;
use ratatui::DefaultTerminal;
use ratatui::layout::Size;
use ratatui::widgets::Clear;
use tokio::sync::mpsc::{self, UnboundedSender};
use tokio::time::MissedTickBehavior;

use crate::app::{App, Effect, Message, Mouse, OfDiff, Panel, Version, commit_status};
use crate::images::Images;
use crate::pane::PaneId;
use crate::popup::MessageFor;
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
    let result = event_loop(&mut terminal, app, repo, state_path).await;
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
    repo: Repo,
    state_path: Option<PathBuf>,
) -> Result<()> {
    let (channel, mut receiver) = mpsc::unbounded_channel();
    let (terminal_channel, mut terminal_requests) = mpsc::unbounded_channel();
    let sender = Sender {
        channel,
        terminal: terminal_channel,
        repo: 0,
    };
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
    app.capabilities = runner.session.capabilities();
    let mut events = EventStream::new();
    let mut spinner = tokio::time::interval(view::SPINNER_RATE);
    spinner.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let mut effects = start(&mut app, terminal.size()?);
    let mouse_events = app.config.gui.mouse_events;
    let prompt_to_return = app.config.prompt_to_return_from_subprocess;
    // Events that change nothing, such as the pointer moving, draw no frame.
    let mut redraw = true;
    let mut resumed = false;
    let mut images = Images::default();
    loop {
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
                    runner.run(Effect::Core(Command::Refresh));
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
                        let name = repo_name(&opened);
                        runner.open(opened);
                        app = App::new(name, app.config.clone(), app.background);
                        app.capabilities = runner.session.capabilities();
                        app.parent_repos = parents;
                        if let Some(tab) = open_on {
                            app.open_on(tab);
                        }
                        opened_effects = start(&mut app, terminal.size()?);
                    }
                    Err(error) => app.notice = Some(error_text(error)),
                },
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
            resumed = false;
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
            Some((repo, command)) = terminal_requests.recv() => {
                if repo != runner.sender.repo {
                    continue;
                }
                let result;
                (events, result) = suspended(
                    events,
                    mouse_events,
                    run_git_in_terminal(command, prompt_to_return),
                )
                .await?;
                resumed = true;
                runner.session.send(Command::TerminalFinished(result));
                continue;
            }
            Some((repo, message)) = receiver.recv() => {
                if repo != runner.sender.repo && !matches!(message, Message::CommandLogged(_)) {
                    continue;
                }
                message
            }
            // Only to draw the spinner's next frame.
            _ = spinner.tick(), if app.statuses.waiting() => {
                redraw = true;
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

/// How long a popup that wasn't expected is shown before it takes keys.
const TIME_TO_READ: Duration = Duration::from_millis(500);

/// lazygit's wait before a render says it is loading.
const LOADING_DELAY: Duration = Duration::from_millis(200);

/// What effects run against.
struct Runner {
    session: Session,
    /// What the sessions of the repositories opened in turn work by.
    settings: Settings,
    fetched: FetchTimes,
    /// The repository's commands, to make without waiting for it while it is busy, as it is
    /// through a refresh or a commit's hooks.
    commands: Commands,
    sender: Sender,
    os: Arc<config::Os>,
    /// UI-only context for in-flight core reads that carry none in `poorgit-core`.
    pending: Arc<Mutex<Pending>>,
    /// `state.yml`, or `None` to remember nothing.
    state_path: Option<PathBuf>,
}

#[derive(Default)]
struct Pending {
    commit_messages: HashMap<String, VecDeque<MessageFor>>,
    commit_files: HashMap<String, VecDeque<(Panel, bool)>>,
}

/// The context of the oldest read of `hash` still waiting, forgetting `hash` once none is.
fn take_pending<T>(waiting: &mut HashMap<String, VecDeque<T>>, hash: &str) -> Option<T> {
    let queue = waiting.get_mut(hash)?;
    let context = queue.pop_front();
    if queue.is_empty() {
        waiting.remove(hash);
    }
    context
}

fn pane_slot(pane: PaneId) -> usize {
    match pane {
        PaneId::Main => 0,
        PaneId::Secondary => 1,
    }
}

fn slot_pane(slot: usize) -> PaneId {
    match slot {
        0 => PaneId::Main,
        _ => PaneId::Secondary,
    }
}

impl Runner {
    fn new(
        repo: Repo,
        sender: Sender,
        config: &Config,
        forges: Forges,
        background: Background,
        state_path: Option<PathBuf>,
    ) -> Self {
        let settings = Settings {
            git: config.git.clone(),
            refresher: config.refresher.clone(),
            features: config.features,
            forges,
            pull_request_cache: pull_request::Cache::new(),
            agents: config.agents.clone(),
            background,
            tab_width: config.gui.tab_width,
            wrap_diffs: config.gui.wrap_lines_in_diff_view,
        };
        let fetched = FetchTimes::default();
        let os = Arc::new(config.os.clone());
        let pending = Arc::default();
        Self {
            commands: repo.commands(),
            session: open_session(
                repo,
                settings.clone(),
                fetched.clone(),
                &sender,
                os.clone(),
                Arc::clone(&pending),
            ),
            settings,
            fetched,
            sender,
            os,
            pending,
            state_path,
        }
    }

    /// Puts `repo` in place of the repository open, whose late messages are dropped.
    fn open(&mut self, repo: Repo) {
        self.commands = repo.commands();
        self.sender = self.sender.next();
        self.pending = Arc::default();
        self.session = open_session(
            repo,
            self.settings.clone(),
            self.fetched.clone(),
            &self.sender,
            self.os.clone(),
            Arc::clone(&self.pending),
        );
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
            Effect::Core(command) => self.session.send(command),
            Effect::Sync(op) => self.session.send(Command::Sync(op)),
            Effect::DiffOptions {
                context,
                ignore_whitespace,
            } => {
                let git = &mut self.settings.git;
                git.diff_context_size = context;
                git.ignore_whitespace_in_diff_view = ignore_whitespace;
                self.session.send(Command::SetDiffOptions {
                    context,
                    ignore_whitespace,
                });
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
                self.session.send(Command::AnswerCredential(answer));
            }
            Effect::AddWorktree { path, base, branch } => {
                self.session
                    .send(Command::AddWorktree { path, base, branch });
            }
            Effect::Undo { step, redo } => self.session.send(Command::Undo { step, redo }),
            Effect::Remote(op) => self.session.send(Command::Remote(op)),
            Effect::LoadBranchCommits { of, limit, reload } => {
                self.session
                    .send(Command::LoadBranchCommits { of, limit, reload });
            }
            Effect::Discard { op, accepted } => {
                self.session.send(Command::Discard { op, accepted })
            }
            Effect::CheckMarkedBase(hash) => self.session.send(Command::CheckMarkedBase(hash)),
            Effect::PlanMerge(branch) => self.session.send(Command::PlanMerge(branch)),
            Effect::PlanRebase { branch, name } => {
                self.session.send(Command::PlanRebase { branch, name });
            }
            Effect::PlanUpstreamOptions(branch) => {
                self.session.send(Command::FindBaseBranch(branch));
            }
            Effect::Tag(op) => self.session.send(Command::Tag(op)),
            Effect::Stash { op, accepted } => {
                self.session.send(Command::Stash { op, accepted });
            }
            Effect::Rebase { op, accepted } => {
                self.session.send(Command::Rebase { op, accepted });
            }
            Effect::Branch(op) => self.session.send(Command::Branch(op)),
            Effect::Checkout(checkout) => self.session.send(Command::Checkout(checkout)),
            Effect::LoadConflicts(path) => self.session.send(Command::LoadConflicts(path)),
            Effect::WriteFile { path, content } => {
                self.session.send(Command::WriteFile { path, content });
            }
            Effect::MergeFile { path, strategy } => {
                self.session.send(Command::MergeFile { path, strategy });
            }
            Effect::ResolveConflict { path, resolution } => {
                self.session
                    .send(Command::ResolveConflict { path, resolution });
            }
            Effect::LoadCommitMessage { hash, then } => {
                lock(&self.pending)
                    .commit_messages
                    .entry(hash.clone())
                    .or_default()
                    .push_back(then);
                self.session.send(Command::LoadCommitMessage(hash));
            }
            Effect::LoadCommitFiles {
                panel,
                hash,
                reload,
            } => {
                lock(&self.pending)
                    .commit_files
                    .entry(hash.clone())
                    .or_default()
                    .push_back((panel, reload));
                self.session.send(Command::LoadCommitFiles(hash));
            }
            Effect::Render {
                pane,
                request,
                rows_wanted,
            } => {
                let slow = Message::RenderSlow {
                    pane,
                    request: request.clone(),
                };
                self.send_after(LOADING_DELAY, slow);
                self.session.send(Command::Render {
                    slot: pane_slot(pane),
                    request,
                    rows_wanted,
                });
            }
            Effect::ReadRender { pane, rows } => {
                self.session.send(Command::ReadRender {
                    slot: pane_slot(pane),
                    rows,
                });
            }
            Effect::StopRender(pane) => {
                self.session.send(Command::StopRender(pane_slot(pane)));
            }
            Effect::Stage(files) => self.session.send(Command::Stage(files)),
            Effect::StageEntities { renderer, stagings } => {
                self.session
                    .send(Command::StageEntities { renderer, stagings });
            }
            Effect::ToggleStaged(shown) => self.session.send(Command::ToggleStaged(shown)),
            Effect::StageAll => self.session.send(Command::StageAll),
            Effect::FindUnstaged(operation) => self.session.send(Command::FindUnstaged(operation)),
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
            Effect::CopyPatch(patch) => self.session.send(Command::BuildPatch(patch)),
            Effect::WriteComment { on, text } => {
                self.session.send(Command::WriteComment { on, text });
            }
            Effect::FindAgents { comment, worktrees } => {
                self.session
                    .send(Command::FindAgents { comment, worktrees });
            }
            Effect::SendComment { agent, comment } => {
                self.session.send(Command::SendComment { agent, comment });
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
            Effect::LoadCachedPullRequests => self.session.send(Command::LoadCachedPullRequests),
            Effect::FetchPullRequests(fetch) => {
                self.session.send(Command::FetchPullRequests(fetch));
            }
            Effect::LoadReviews(remotes) => self.session.send(Command::LoadReviews(remotes)),
            Effect::FetchReviewCommits(commits) => {
                self.session.send(Command::FetchReviewCommits(commits));
            }
            Effect::LoadReviewThreads(pull_request) => {
                self.session.send(Command::LoadReviewThreads(pull_request));
            }
            Effect::DeleteComment { pull_request, id } => {
                self.session
                    .send(Command::DeleteComment { pull_request, id });
            }
            Effect::Review(request) => self.session.send(Command::Review(request)),
            Effect::SetGithubBaseRemote(remote) => {
                self.session.send(Command::SetGithubBaseRemote(remote));
            }
            Effect::Commit {
                summary,
                description,
                skip_hooks,
            } => self.session.send(Command::Commit(CommitOp::Commit {
                summary,
                description,
                skip_hooks,
            })),
            Effect::Amend => self.session.send(Command::Commit(CommitOp::Amend)),
            Effect::CommitInEditor => self.session.send(Command::Commit(CommitOp::InEditor)),
            Effect::RewordHeadInEditor => {
                self.session
                    .send(Command::Commit(CommitOp::RewordHeadInEditor));
            }
            Effect::RewordInEditor { base, hash } => {
                self.session
                    .send(Command::Commit(CommitOp::RewordInEditor { base, hash }));
            }
            Effect::MergeTool => self.session.send(Command::Commit(CommitOp::MergeTool)),
            // Run by the event loop, which can hand them the terminal or replace the repository.
            Effect::RunEditor(_) | Effect::OpenRepo { .. } => {}
            Effect::Probe(renderer) => self.session.send(Command::ProbeRenderer(renderer)),
            Effect::FindConsumers(request) => self.session.send(Command::FindConsumers(request)),
        }
    }
}

/// Runs `command` in the terminal, as lazygit's `runSubprocess` does: shown first, and followed by
/// a wait for enter so that its output can be read, always if it fails. The session holds the
/// repository lock meanwhile.
async fn run_git_in_terminal(command: GitCommand, prompt_to_return: bool) -> Result<(), String> {
    tokio::task::spawn_blocking(move || {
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

/// Opens `repo`'s session, whose events go to the event loop through `sender`.
fn open_session(
    repo: Repo,
    settings: Settings,
    fetched: FetchTimes,
    sender: &Sender,
    os: Arc<config::Os>,
    pending: Arc<Mutex<Pending>>,
) -> Session {
    let sender = sender.clone();
    Session::open(repo, settings, fetched, move |event| {
        let message = match event {
            CoreEvent::Refreshed(snapshot) => {
                Message::Refreshed(snapshot.map(|snapshot| *snapshot))
            }
            CoreEvent::Fetched => Message::FetchedInBackground,
            CoreEvent::Started(action) => Message::ActionStarted(action),
            CoreEvent::Staged(result) => Message::Staged(result),
            CoreEvent::StagedAll(result) => Message::StagedAll(result),
            CoreEvent::Discarded { op, result } => Message::Discarded { op, result },
            CoreEvent::BranchDone { op, result } => Message::BranchDone { op, result },
            CoreEvent::WorktreeAdded { path, result } => Message::WorktreeAdded { path, result },
            CoreEvent::BranchCommitsLoaded {
                of,
                limit,
                reload,
                result,
            } => Message::BranchCommitsLoaded {
                of,
                limit,
                reload,
                result,
            },
            CoreEvent::BaseBranchFound { branch, result } => Message::UpstreamOptionsPlanned {
                branch,
                base_branch: result,
            },
            CoreEvent::Rebased { op, result } => Message::Rebased { op, result },
            CoreEvent::MarkedBaseChecked { hash, in_branch } => {
                Message::MarkedBaseChecked { hash, in_branch }
            }
            CoreEvent::MergePlanned { branch, plan } => Message::MergePlanned { branch, plan },
            CoreEvent::RebasePlanned {
                branch,
                name,
                base_branch,
            } => Message::RebasePlanned {
                branch,
                name,
                base_branch,
            },
            CoreEvent::UnstagedFound { operation, result } => {
                Message::UnstagedFound { operation, result }
            }
            CoreEvent::ConflictsLoaded { path, result } => {
                Message::ConflictsLoaded { path, result }
            }
            CoreEvent::FileWritten(result) => {
                if let Err(error) = result {
                    send(&sender, Message::Notice(error));
                }
                Message::Refresh
            }
            CoreEvent::ConflictResolved(result) => Message::Staged(result.map(|()| Vec::new())),
            CoreEvent::HookStarted => Message::HookStarted,
            CoreEvent::HookFinished { failed } => Message::HookFinished { failed },
            CoreEvent::CredentialRequested(credential) => Message::CredentialRequested(credential),
            CoreEvent::Synced { op, result } => Message::Synced { op, result },
            CoreEvent::StashDone { op, result } => Message::StashDone { op, result },
            CoreEvent::TagDone { op, result } => Message::TagDone { op, result },
            CoreEvent::RemoteDone { op, result } => Message::RemoteDone { op, result },
            CoreEvent::PullRequestsCached(cached) => Message::PullRequestsCached(cached),
            CoreEvent::PullRequestsFetched(fetched) => Message::PullRequestsFetched(fetched),
            CoreEvent::ReviewsLoaded(loaded) => Message::ReviewsLoaded(loaded),
            CoreEvent::ReviewCommitsFetched {
                commits,
                merge_base,
            } => Message::ReviewCommitsFetched {
                commits,
                merge_base,
            },
            CoreEvent::ReviewThreadsLoaded { id, threads } => {
                Message::ReviewThreadsLoaded { id, threads }
            }
            CoreEvent::CommentDeleted(result) => Message::CommentDeleted(result),
            CoreEvent::Reviewed { request, result } => Message::Reviewed { request, result },
            CoreEvent::GithubBaseRemoteSet(result) => Message::GithubBaseRemoteSet(result),
            CoreEvent::TerminalRequested(command) => {
                if sender.terminal.send((sender.repo, command)).is_err() {
                    // UI already exited.
                }
                return;
            }
            CoreEvent::Committed { op, result } => Message::Committed {
                status: commit_status(&op),
                result,
            },
            CoreEvent::Undone { redo, result } => Message::Undone { redo, result },
            CoreEvent::CommitMessageLoaded { hash, result } => {
                let Some(then) = take_pending(&mut lock(&pending).commit_messages, &hash) else {
                    return;
                };
                Message::CommitMessageLoaded { hash, then, result }
            }
            CoreEvent::CommitFilesLoaded { hash, result } => {
                let Some((panel, reload)) = take_pending(&mut lock(&pending).commit_files, &hash)
                else {
                    return;
                };
                Message::CommitFilesLoaded {
                    panel,
                    hash,
                    reload,
                    result,
                }
            }
            CoreEvent::PatchBuilt(result) => {
                let result =
                    result.and_then(|text| copy_to_clipboard(&os, &text).map_err(error_text));
                Message::Copied {
                    what: "Patch",
                    result,
                }
            }
            CoreEvent::Rendered {
                slot,
                request,
                update,
            } => Message::Rendered {
                pane: slot_pane(slot),
                request,
                update,
            },
            CoreEvent::RenderNotice(notice) => Message::Notice(notice),
            CoreEvent::RendererProbed { renderer, speaks } => Message::Probed { renderer, speaks },
            CoreEvent::ConsumersFound { request, report } => {
                Message::FoundConsumers { request, report }
            }
            CoreEvent::CommentWritten(result) => Message::CommentWritten(result),
            CoreEvent::AgentsFound { comment, found } => Message::AgentsFound { comment, found },
            CoreEvent::CommentSent {
                comment,
                to,
                result,
            } => Message::CommentSent {
                comment,
                to,
                result,
            },
        };
        send(&sender, message);
    })
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Sends the event loop messages about the repository open when it was made, so that those
/// about one switched away from can be dropped.
#[derive(Clone)]
struct Sender {
    channel: UnboundedSender<(u64, Message)>,
    terminal: UnboundedSender<(u64, GitCommand)>,
    /// Counts the repositories opened.
    repo: u64,
}

impl Sender {
    /// The sender for the next repository opened.
    fn next(&self) -> Self {
        Self {
            channel: self.channel.clone(),
            terminal: self.terminal.clone(),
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
    use std::time::Instant;

    use poorgit_core::rebase::rebase;
    use poorgit_core::{
        BranchFailure, BranchOp, Checkout, DiffRequest, RebaseFailure, RebaseOp, Source,
    };
    use poorgit_git::test_support::git;
    use poorgit_git::{DiffSide, DiscardLoss, Operation, OperationStep};
    use pretty_assertions::assert_eq;

    use super::*;
    use crate::popup::Popup;

    fn test_sender(channel: UnboundedSender<(u64, Message)>) -> Sender {
        Sender {
            channel,
            terminal: mpsc::unbounded_channel().0,
            repo: 0,
        }
    }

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
        assert_quits_during(|| run_in_background(&test_sender(channel), "sleep 3".into()))
    }

    #[test]
    fn finds_the_editor_while_a_commits_hooks_run() -> Result<()> {
        let (_dir, repo) = repo_with("one\n", "two\n")?;
        let (channel, mut receiver) = mpsc::unbounded_channel();
        let (terminal, mut terminal_requests) = mpsc::unbounded_channel();
        let mut config = Config::default();
        config.os.edit = "edit {{filename}}".into();
        config.os.edit_in_terminal = Some(true);
        config.git.auto_refresh = false;
        config.git.auto_fetch = false;
        let runtime = tokio::runtime::Runtime::new()?;
        let _entered = runtime.enter();
        let sender = Sender {
            channel,
            terminal,
            repo: 0,
        };
        let mut runner = Runner::new(
            repo,
            sender,
            &config,
            Forges::default(),
            Background::Dark,
            None,
        );
        // Holds the session's repository lock until TerminalFinished arrives.
        runner.run(Effect::CommitInEditor);
        let asked = runtime.block_on(async {
            tokio::time::timeout(Duration::from_secs(5), terminal_requests.recv()).await
        });
        assert!(matches!(asked, Ok(Some(_))), "{asked:?}");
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
            run_in_background(&test_sender(channel), command.into());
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
    }

    impl Conflicting {
        fn new() -> Result<Self> {
            let (dir, _) = repo_with("base\n", "base\n")?;
            git(dir.path(), &["config", "user.name", "poorgit"])?;
            git(dir.path(), &["config", "user.email", "poorgit@example.com"])?;
            Ok(Self { dir })
        }

        fn git(&self, args: &[&str]) -> Result<String> {
            git(self.dir.path(), args)
        }

        fn commit(&self, name: &str) -> Result<()> {
            std::fs::write(self.dir.path().join("file1"), name)?;
            self.git(&["commit", "-q", "-am", name])?;
            Ok(())
        }
    }

    fn conflicts(operation: poorgit_git::Operation) -> Result<(), RebaseFailure> {
        Err(RebaseFailure::Conflicts {
            operation: Some(operation),
            left: Vec::new(),
        })
    }

    /// A runner of `repo` with the default config, whose messages go to `channel`.
    fn runner_sending(repo: Repo, channel: UnboundedSender<(u64, Message)>) -> Runner {
        runner_with_settings(repo, channel, Settings::default())
    }

    fn runner_with_settings(
        repo: Repo,
        channel: UnboundedSender<(u64, Message)>,
        mut settings: Settings,
    ) -> Runner {
        let sender = test_sender(channel);
        // Without timers, which would need a runtime.
        settings.git.auto_refresh = false;
        settings.git.auto_fetch = false;
        let os = Arc::default();
        let pending = Arc::default();
        Runner {
            commands: repo.commands(),
            session: open_session(
                repo,
                settings.clone(),
                FetchTimes::default(),
                &sender,
                Arc::clone(&os),
                Arc::clone(&pending),
            ),
            settings,
            fetched: FetchTimes::default(),
            sender,
            os,
            pending,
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
        let mut runner = runner_sending(Repo::open(stopped.dir.path())?, channel);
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
                runner.run(Effect::Core(Command::Refresh));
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
        let mut runner = runner_sending(repo, channel);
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
            state_path: Some(dir.path().join("file1").join("state.yml")),
            ..runner_sending(repo, channel)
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
        let mut runner = runner_with_settings(
            repo,
            channel,
            Settings {
                wrap_diffs: false,
                ..Settings::default()
            },
        );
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

    #[tokio::test]
    async fn keeps_changed_diff_options_in_a_repository_opened_next() -> Result<()> {
        let before: String = (1..=9).map(|line| format!("{line}\n")).collect();
        let after = before.replace("5\n", "five\n");
        let (_first, repo) = repo_with(&before, &after)?;
        let (channel, mut messages) = mpsc::unbounded_channel();
        let mut runner = runner_sending(repo, channel);
        runner.run(Effect::DiffOptions {
            context: 1,
            ignore_whitespace: false,
        });
        let (_next, repo) = repo_with(&before, &after)?;
        runner.open(repo);

        let request = DiffRequest {
            path: "file1".into(),
            paths: ["file1".into()].into(),
            source: Source::Side(DiffSide::Unstaged),
            renderer: None,
            columns: 40,
            rows: 20,
            context: 1,
            ignore_whitespace: false,
        };
        runner.run(Effect::Render {
            pane: PaneId::Main,
            request: request.clone(),
            rows_wanted: usize::MAX,
        });
        let mut rows = Vec::new();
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
                rows.extend(update.rows.into_iter().map(|row| row.text));
                if update.done {
                    break;
                }
            }
        }
        assert!(
            rows.iter().any(|row| row.starts_with("@@ -4,3 +4,3 @@")),
            "{rows:#?}"
        );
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
    fn tells_messages_about_a_repository_left_from_the_one_open() -> Result<()> {
        let (channel, mut receiver) = mpsc::unbounded_channel();
        let left = test_sender(channel);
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
}

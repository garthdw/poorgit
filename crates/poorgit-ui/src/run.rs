use std::borrow::Cow;
use std::io::stdout;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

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
use poorgit_config::{self as config, AppState, Background, add_shell_command};
use poorgit_core::reviews::TIME_TO_RECHECK;
use poorgit_core::{
    Command, Event as CoreEvent, FetchTimes, Session, Settings, diff_tool_command, edit_command,
    full_path, paths_to_open,
};
use poorgit_git::{Commands, GitCommand, Repo, recent_repositories};
use poorgit_graph::Symbols;
use poorgit_hosting::forge::Forges;
use poorgit_hosting::pull_request;
use poorgit_platform::shell;
use ratatui::DefaultTerminal;
use ratatui::layout::{Position, Size};
use ratatui::widgets::Clear;
use tokio::sync::mpsc::{self, UnboundedSender};
use tokio::time::MissedTickBehavior;

use crate::app::{App, Effect, Message, Mouse, TerminalUser};
use crate::images::Images;
use crate::pane::PaneId;
use crate::pictures::Pixels;
use crate::task::{EndIn, Going, Opening};
use crate::view;

/// Runs poorgit on `repo`, with `loaded` from `config_dir`, or without one from the default
/// directory. `version` is the one to show.
pub async fn run(
    repo: Repo,
    loaded: Loaded,
    config_dir: Option<&Path>,
    version: &'static str,
) -> Result<()> {
    let files = Files {
        config: config::config_path(config_dir),
        state: AppState::path(config_dir),
    };
    let repo_name = repo_name(&repo);
    // Asked before the UI starts reading stdin, or the two race for the terminal's answer.
    let background = crate::theme::detect_background();
    let style = loaded.config.gui.commit_graph_style;
    // One that left that without any answer would only hold up the start again.
    let answers = !matches!(background, Err(terminal_colorsaurus::Error::Timeout(_)));
    let graph_symbols = crate::terminal::graph_symbols(style, answers);
    let background = background.unwrap_or(Background::Dark);
    let mut app = App::new(repo_name, loaded.config, background);
    app.graph_symbols = graph_symbols;
    app.version = version;
    let mut notices = Vec::new();
    if !loaded.unknown_keys.is_empty() {
        let unknown_keys: Vec<String> = (loaded.unknown_keys.iter())
            .map(ToString::to_string)
            .collect();
        notices.push(format!(
            "config.yml has settings lazygit doesn't have either: {}",
            unknown_keys.join(", ")
        ));
    }
    let state = files.load_state().unwrap_or_else(|error| {
        notices.push(error_text(error));
        AppState::default()
    });
    let shown = app.command_log.shown() && !state.hide_command_log;
    app.command_log.set_shown(shown);
    app.popups.restore_shell_commands(state.shell_commands);
    app.notice = (!notices.is_empty()).then(|| notices.join("; "));
    let mouse = app.config.gui.mouse_events;
    let mut terminal = enter_terminal(mouse)?;
    let result = event_loop(&mut terminal, app, repo, files).await;
    let left = leave_terminal(mouse);
    if let Ok(Some(session)) = result {
        finish_session(session);
        return left;
    }
    result.map(|_| ()).and(left)
}

fn format_finishing(items: &[String]) -> String {
    format!("finishing {}", items.join(", "))
}

/// Prints a plain line naming what quitting is still waiting for, and clears it once settled.
fn finish_session(session: Session) {
    use std::io::IsTerminal as _;

    let mut stderr = std::io::stderr().lock();
    let is_terminal = stderr.is_terminal();
    let mut shown = false;
    session.finish(|items| {
        if is_terminal {
            let line = format!("\r\x1b[K{}", format_finishing(items));
            write_stderr(&mut stderr, &line);
        }
        shown = true;
    });
    if shown && is_terminal {
        write_stderr(&mut stderr, "\r\x1b[K");
    }
}

fn write_stderr(stderr: &mut impl std::io::Write, text: &str) {
    if stderr.write_all(text.as_bytes()).is_err() || stderr.flush().is_err() {
        // Stderr closed while quitting.
    }
}

/// Writes `directory` to the file that a shell function names in `POORGIT_NEW_DIR_FILE`, to go
/// there once poorgit has quit.
fn tell_shell(directory: &Path) -> Result<()> {
    let Some(file) = std::env::var_os("POORGIT_NEW_DIR_FILE").filter(|file| !file.is_empty())
    else {
        return Ok(());
    };
    std::fs::write(&file, directory.as_os_str().as_encoded_bytes())
        .with_context(|| format!("couldn't write {}", Path::new(&file).display()))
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
    let _leaving = poorgit_platform::LeavingInterrupts::start()?;
    leave_terminal(mouse)?;
    let result = run.await;
    resume_terminal(mouse)?;
    Ok((EventStream::new(), result))
}

/// The size of a cell in pixels, if the terminal draws images and says.
fn cell_size() -> Option<Pixels> {
    let window = crossterm::terminal::window_size()
        .ok()
        .filter(|_| poorgit_renderer::terminal_places_images())?;
    let cell = |pixels: u16, cells: u16| pixels.checked_div(cells).filter(|&side| side > 0);
    let width = cell(window.width, window.columns)?;
    Some((width.into(), cell(window.height, window.rows)?.into()))
}

fn start(app: &mut App, size: Size) -> Vec<Effect> {
    let mut effects = resized(app, size);
    effects.extend(app.start());
    effects
}

fn resized(app: &mut App, size: Size) -> Vec<Effect> {
    app.pictures.cell = cell_size();
    app.update(Message::Resize {
        width: size.width,
        height: size.height,
    })
}

async fn event_loop(
    terminal: &mut DefaultTerminal,
    mut app: App,
    repo: Repo,
    files: Files,
) -> Result<Option<Session>> {
    let (channel, mut receiver) = mpsc::unbounded_channel();
    let (terminal_channel, mut terminal_requests) = mpsc::unbounded_channel();
    let sender = Sender {
        channel,
        terminal: terminal_channel,
        repo: 0,
    };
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
        app.graph_symbols,
        files,
    )?;
    runner.remember_opened();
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
    let mut last_key = LastKey::default();
    loop {
        let mut following = Vec::new();
        for effect in effects.drain(..) {
            match effect {
                Effect::GiveTerminal(to) => {
                    let result;
                    let run = runner.run_in_terminal(to, prompt_to_return);
                    (events, result) = suspended(events, mouse_events, run).await?;
                    if let Err(error) = result {
                        app.notice = Some(error_text(error));
                    }
                    resumed = true;
                    // poorgit isn't told that the terminal was resized while it was stopped.
                    following.extend(resized(&mut app, terminal.size()?));
                    runner.run(Effect::Core(Command::Refresh));
                }
                Effect::OpenRepo {
                    opening:
                        Opening {
                            path,
                            going,
                            open_on,
                        },
                    drop_waiting,
                } => match Repo::open(&path, runner.commands().git()) {
                    Ok(opened) => {
                        let mut parents = app.parent_repos.clone();
                        match going {
                            Going::Into => parents.push(runner.commands().workdir().to_owned()),
                            Going::Back => {
                                parents.pop();
                            }
                            Going::Across => {}
                            Going::Elsewhere => parents.clear(),
                        }
                        if drop_waiting {
                            runner.session.send(Command::DropWaiting);
                        }
                        let name = repo_name(&opened);
                        runner.open(opened, &app.config.git);
                        runner.remember_opened();
                        app = app.switched_to(name);
                        app.capabilities = runner.session.capabilities();
                        app.parent_repos = parents;
                        if let Some(tab) = open_on {
                            app.open_on(tab);
                        }
                        following = start(&mut app, terminal.size()?);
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
        if let Some(end_in) = app.quit {
            images.free_others(&mut stdout(), [])?;
            let told = match end_in {
                EndIn::OpenRepository => tell_shell(runner.commands().workdir()),
                EndIn::StartingDirectory => tell_shell(&std::env::current_dir()?),
            };
            told?;
            return Ok(Some(runner.session));
        }
        if !following.is_empty() {
            effects = following;
            continue;
        }
        if redraw || resumed {
            let shown = app.shown_images();
            images.send(&mut stdout(), shown.iter().copied())?;
            terminal.draw(|frame| view::draw(frame, &app))?;
            // Only once nothing on screen shows them, so that none is seen to go.
            images.free_others(&mut stdout(), shown)?;
            redraw = false;
            resumed = false;
        }
        let message = tokio::select! {
            event = events.next() => match event {
                Some(Ok(Event::Key(event))) if event.kind == KeyEventKind::Press => match key(&event) {
                    Some(key) => last_key.press(key, Instant::now()),
                    None => continue,
                },
                Some(Ok(Event::Resize(width, height))) => Message::Resize { width, height },
                Some(Ok(Event::FocusGained)) => Message::Refresh,
                Some(Ok(Event::Paste(text))) => Message::Paste(text),
                Some(Ok(Event::Mouse(event))) if event.kind == MouseEventKind::Moved => {
                    redraw = app.hover(Position::new(event.column, event.row));
                    continue;
                }
                Some(Ok(Event::Mouse(event))) => match mouse(&event) {
                    Some(kind) => Message::Mouse { kind, column: event.column, row: event.row },
                    None => continue,
                },
                Some(Ok(_)) => continue,
                Some(Err(error)) => return Err(error).context("reading terminal events"),
                None => return Ok(Some(runner.session)),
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
                effects = resized(&mut app, terminal.size()?);
                continue;
            }
            Some((repo, message)) = receiver.recv() => {
                if repo != runner.sender.repo && !matches!(message, Message::Core(CoreEvent::CommandLogged(_))) {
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
        if matches!(message, Message::Resize { .. }) {
            app.pictures.cell = cell_size();
        }
        effects = app.update(message);
        redraw = true;
        // What else has arrived meanwhile, such as the rest of a render being read, is handled
        // before the next frame is drawn, rather than drawing a frame for each.
        while let Ok((repo, message)) = receiver.try_recv() {
            // The command log is of the session, whichever repository ran the command.
            if repo == runner.sender.repo
                || matches!(message, Message::Core(CoreEvent::CommandLogged(_)))
            {
                effects.extend(app.update(message));
            }
        }
    }
}

/// How long a popup that wasn't expected is shown before it takes keys.
const TIME_TO_READ: Duration = Duration::from_millis(500);

/// The longest a key that is held is taken to need before its first repeat, for which systems
/// mostly wait up to 500ms. A longer wait would ignore more of the presses meant to undo the last.
const FIRST_REPEAT_WAIT: Duration = Duration::from_millis(550);

/// The longest between the repeats after the first, which come far sooner. Without a limit of their
/// own, a key held soon after it was pressed would pass for held since that press.
const NEXT_REPEAT_WAIT: Duration = Duration::from_millis(250);

/// The key pressed last, to tell a key that is held from one pressed again. Few terminals say when
/// a key is released, and asking those that can changes how they send other keys.
#[derive(Default)]
struct LastKey(Option<Pressed>);

struct Pressed {
    key: Key,
    at: Instant,
    is_repeat: bool,
}

impl LastKey {
    fn press(&mut self, key: Key, now: Instant) -> Message {
        let is_repeat = self.0.as_ref().is_some_and(|last| {
            let wait = if last.is_repeat {
                NEXT_REPEAT_WAIT
            } else {
                FIRST_REPEAT_WAIT
            };
            last.key == key && now.duration_since(last.at) < wait
        });
        self.0 = Some(Pressed {
            key,
            at: now,
            is_repeat,
        });
        if is_repeat {
            Message::KeyRepeat(key)
        } else {
            Message::Key(key)
        }
    }
}

/// lazygit's wait before a render says it is loading.
const LOADING_DELAY: Duration = Duration::from_millis(200);

/// poorgit's own files, where there is a directory for them.
#[derive(Debug, Clone, Default)]
struct Files {
    config: Option<PathBuf>,
    /// Without it, nothing is remembered.
    state: Option<PathBuf>,
}

impl Files {
    fn load_state(&self) -> Result<AppState> {
        (self.state.as_deref()).map_or(Ok(AppState::default()), AppState::load)
    }
}

/// What effects run against.
struct Runner {
    session: Session,
    /// What the sessions of the repositories opened in turn work by, but for the git config,
    /// which `open` is given as the app has it then.
    settings: Settings,
    fetched: FetchTimes,
    sender: Sender,
    os: Arc<config::Os>,
    files: Files,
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
        graph_symbols: Symbols,
        files: Files,
    ) -> Result<Self> {
        let sequence_editor =
            std::env::current_exe().context("couldn't find poorgit's executable for git to run")?;
        let settings = Settings {
            forges,
            pull_request_cache: pull_request::Cache::named("github_pull_requests.json"),
            review_cache: pull_request::Cache::named("open_pull_requests.json"),
            background,
            graph_symbols,
            sequence_editor: Some(sequence_editor),
            ..Settings::from_config(config)
        };
        let fetched = FetchTimes::default();
        let os = Arc::new(config.os.clone());
        Ok(Self {
            session: open_session(repo, settings.clone(), fetched.clone(), &sender, os.clone()),
            settings,
            fetched,
            sender,
            os,
            files,
        })
    }

    /// Puts `repo` in place of the repository open, whose late messages are dropped. Its session
    /// works by `git`, the config as it is now, with the diff options changed since startup.
    fn open(&mut self, repo: Repo, git: &config::Git) {
        self.sender = self.sender.next();
        self.session = open_session(
            repo,
            Settings {
                git: git.clone(),
                ..self.settings.clone()
            },
            self.fetched.clone(),
            &self.sender,
            self.os.clone(),
        );
    }

    /// The repository's commands, to make without waiting for it while it is busy, as it is
    /// through a refresh or a commit's hooks.
    fn commands(&self) -> &Commands {
        self.session.commands()
    }

    /// Opens the file or directory at `path` in its default program.
    fn open_file(&self, path: &Path) {
        let description = format!("open {}", path.display());
        run_in_background(&self.sender, self.os.open_command(path), description);
    }

    fn copy(&self, text: String, what: Cow<'static, str>) {
        let os = self.os.clone();
        let sender = self.sender.clone();
        tokio::task::spawn_blocking(move || {
            let result = os.copy_to_clipboard(&text).map_err(error_text);
            send(&sender, Message::Copied { what, result });
        });
    }

    fn send_after(&self, delay: Duration, message: Message) {
        let sender = self.sender.clone();
        tokio::spawn(async move {
            tokio::time::sleep(delay).await;
            send(&sender, message);
        });
    }

    /// Changes `state.yml` with `update`, if anything is remembered.
    fn remember(&self, update: impl FnOnce(&mut AppState) + Send + 'static) {
        let Some(path) = self.files.state.clone() else {
            return;
        };
        let sender = self.sender.clone();
        tokio::task::spawn_blocking(move || {
            if let Err(error) = AppState::update(&path, update) {
                send(&sender, Message::Notice(error_text(error)));
            }
        });
    }

    /// Runs `user` in the terminal, which has to be given to it first: it starts once awaited.
    async fn run_in_terminal(&self, user: TerminalUser, prompt_to_return: bool) -> Result<()> {
        match user {
            TerminalUser::Editor(command) => {
                tokio::task::spawn_blocking(move || shell::run(&command, None)).await?
            }
            TerminalUser::StartingShell => Ok(poorgit_platform::suspend()?),
            TerminalUser::DiffTool {
                source,
                paths,
                is_of_one_file,
            } => {
                let commands = self.commands().clone();
                tokio::task::spawn_blocking(move || {
                    let command = diff_tool_command(&commands, &source, &paths, is_of_one_file)?;
                    command.log();
                    run_shown(&command.display(), command.std_command(), prompt_to_return)
                })
                .await?
            }
            TerminalUser::Shell(command) => {
                let os = self.os.clone();
                let workdir = self.commands().workdir().to_owned();
                self.remember({
                    let command = command.clone();
                    move |state| add_shell_command(&mut state.shell_commands, &command)
                });
                tokio::task::spawn_blocking(move || {
                    let script = os.with_shell_functions(&shell::user_shell(), &command);
                    let mut shell = shell::shell_command(&script);
                    shell.current_dir(workdir);
                    run_shown(&command, shell, prompt_to_return)
                })
                .await?
            }
        }
    }

    /// Opens the editor with the command that `find` gives, once it has.
    fn edit(
        &self,
        find: impl FnOnce(&Commands, &config::Os) -> Result<config::ShellCommand> + Send + 'static,
    ) {
        let commands = self.commands().clone();
        let os = self.os.clone();
        let sender = self.sender.clone();
        tokio::task::spawn_blocking(move || match find(&commands, &os) {
            Ok(command) if command.suspend => {
                send(&sender, Message::EditorFound(command.command));
            }
            Ok(command) => run_in_background(
                &sender,
                shell::shell_command(&command.command),
                command.command,
            ),
            Err(error) => send(&sender, Message::Notice(error_text(error))),
        });
    }

    fn remember_opened(&self) {
        let workdir = self.commands().workdir().to_owned();
        self.remember(move |state| state.repository_opened(&workdir));
    }

    fn run(&mut self, effect: Effect) {
        match effect {
            Effect::Core(command) => self.session.send(command),
            Effect::Autoscroll(tick) => {
                self.send_after(tick.after, Message::Autoscroll(tick.generation))
            }
            Effect::ExpireStatus { id, after } => {
                self.send_after(after, Message::StatusExpired(id))
            }
            Effect::GiveTimeToRead(popup) => {
                self.send_after(TIME_TO_READ, Message::PopupRead(popup))
            }
            Effect::WaitForService => self.send_after(TIME_TO_RECHECK, Message::RecheckReviews),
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
                    // The app tells its renders apart by their requests.
                    id: 0,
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
            Effect::Edit { paths, line, diff } => self
                .edit(move |commands, os| edit_command(commands, os, &paths, line, diff.as_ref())),
            Effect::EditConfig => {
                let path = self.files.config.clone();
                self.edit(move |commands, os| edit_config_command(commands, os, path));
            }
            Effect::OpenFile { path, diff } => {
                match paths_to_open(self.commands().workdir(), &[path], diff.as_ref()) {
                    Ok(paths) => {
                        for path in paths {
                            self.open_file(&path);
                        }
                    }
                    Err(error) => send(&self.sender, Message::Notice(error_text(error))),
                }
            }
            Effect::PlayVideo(path) => self.open_file(&path),
            Effect::FitPicture(fitting) => {
                let sender = self.sender.clone();
                tokio::task::spawn_blocking(move || {
                    let image = fitting.run().map_err(error_text);
                    let fit = fitting.fit;
                    send(&sender, Message::PictureFitted { fit, image });
                });
            }
            Effect::OpenLink(link) => {
                let command = self.os.open_link_command(&link);
                let description = format!("open {link}");
                run_in_background(&self.sender, command, description);
            }
            Effect::Copy { text, what } => self.copy(text, what),
            Effect::ReadClipboard => {
                let os = self.os.clone();
                let sender = self.sender.clone();
                tokio::task::spawn_blocking(move || {
                    let result = os.read_clipboard().map_err(error_text);
                    send(&sender, Message::ClipboardRead(result));
                });
            }
            Effect::CopyFullPath { path, worktree } => {
                let workdir = self.commands().workdir();
                let path = full_path(workdir, worktree.as_deref().unwrap_or(workdir), &path);
                self.copy(path.display().to_string(), "File path".into());
            }
            Effect::FindRecentRepositories => {
                let files = self.files.clone();
                let open = self.commands().workdir().to_owned();
                let git = self.commands().git().clone();
                let sender = self.sender.clone();
                tokio::task::spawn_blocking(move || {
                    let found = (files.load_state())
                        .map(|state| recent_repositories(&state.recent_repositories, &open, &git))
                        .map_err(error_text);
                    send(&sender, Message::RecentRepositoriesFound(found));
                });
            }
            Effect::RememberCommandLog { hidden } => {
                self.remember(move |state| state.hide_command_log = hidden);
            }
            // Run by the event loop, which can hand them the terminal or replace the repository.
            Effect::GiveTerminal(_) | Effect::OpenRepo { .. } => {}
        }
    }
}

/// The command that opens the config at `path`, in a directory made for it if there is none, which
/// an editor couldn't save it in.
fn edit_config_command(
    commands: &Commands,
    os: &config::Os,
    path: Option<PathBuf>,
) -> Result<config::ShellCommand> {
    let path = path.context("There is no directory for config.yml")?;
    if let Some(directory) = path.parent() {
        std::fs::create_dir_all(directory)
            .with_context(|| format!("couldn't make {}", directory.display()))?;
    }
    let path = std::path::absolute(&path)?.display().to_string();
    edit_command(commands, os, &[path], None, None)
}

/// Runs `command` in the terminal, as lazygit's `runSubprocess` does: shown first, and followed by
/// a wait for enter so that its output can be read, always if it fails. The session holds the
/// repository lock meanwhile.
async fn run_git_in_terminal(command: GitCommand, prompt_to_return: bool) -> Result<(), String> {
    tokio::task::spawn_blocking(move || {
        command.log();
        run_shown(&command.display(), command.std_command(), prompt_to_return).map_err(error_text)
    })
    .await
    .map_err(|error| error.to_string())?
}

/// Runs `command`, which is shown as `shown`, in the terminal, waiting for enter after it if
/// `prompt_to_return` or it fails.
fn run_shown(
    shown: &str,
    mut command: std::process::Command,
    prompt_to_return: bool,
) -> Result<()> {
    println!("\n{}\n", format!("+ {shown}").blue());
    let status = command.status();
    let succeeded = status.as_ref().is_ok_and(std::process::ExitStatus::success);
    if prompt_to_return || !succeeded {
        print!("\n{}", "Press enter to return to poorgit".green());
        std::io::Write::flush(&mut stdout())?;
        std::io::stdin().read_line(&mut String::new())?;
    }
    let status = status.with_context(|| format!("couldn't run {shown}"))?;
    anyhow::ensure!(status.success(), "{shown} failed: {status}");
    Ok(())
}

/// Runs `job` on a thread that quitting doesn't wait for, as it does for tokio's blocking ones: for
/// what may be slow, such as the network, and loses nothing by being cut off.
fn spawn_detached(job: impl FnOnce() + Send + 'static) {
    std::thread::spawn(job);
}

/// Runs `command` while poorgit carries on, saying so if it fails.
fn run_in_background(sender: &Sender, command: std::process::Command, description: String) {
    let sender = sender.clone();
    // The command may be an editor.
    spawn_detached(move || {
        // Not a pipe, which an application the command leaves running would hold open, and be
        // killed for writing to once poorgit quits.
        let result = tempfile::tempfile()
            .map_err(Into::into)
            .and_then(|printed| shell::run_command(command, &description, Some(printed)));
        if let Err(error) = result {
            send(&sender, Message::Notice(error_text(error)));
        }
    });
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
) -> Session {
    let sender = sender.clone();
    Session::open(repo, settings, fetched, move |event| {
        let message = match event {
            CoreEvent::TerminalRequested(command) => {
                if sender.terminal.send((sender.repo, command)).is_err() {
                    // UI already exited.
                }
                return;
            }
            CoreEvent::TextRead { what, result } => {
                let result =
                    result.and_then(|text| os.copy_to_clipboard(&text).map_err(error_text));
                Message::Copied {
                    what: what.into(),
                    result,
                }
            }
            CoreEvent::Rendered {
                slot,
                request,
                update,
                ..
            } => Message::Rendered {
                pane: slot_pane(slot),
                request,
                update,
            },
            CoreEvent::RenderNotice(notice) => Message::Notice(notice),
            CoreEvent::OrderReady { slot, .. } => Message::OrderReady(slot_pane(slot)),
            event => Message::Core(event),
        };
        send(&sender, message);
    })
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

/// The config's key for a terminal's key event. Shift is in a character's case already, but the
/// config has it apart where a letter goes with another modifier, as in `<alt+shift+c>`.
fn key(event: &KeyEvent) -> Option<Key> {
    let modifiers = event.modifiers;
    let is_shifted_letter = matches!(event.code, KeyCode::Char('A'..='Z'))
        && modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::META);
    let code = match event.code {
        KeyCode::Char(letter) if is_shifted_letter => {
            keybindings::KeyCode::Char(letter.to_ascii_lowercase())
        }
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
    Some(Key {
        code,
        ctrl: modifiers.contains(KeyModifiers::CONTROL),
        alt: modifiers.contains(KeyModifiers::ALT),
        shift: is_shifted_letter
            || modifiers.contains(KeyModifiers::SHIFT)
                && !matches!(
                    code,
                    keybindings::KeyCode::Char(_) | keybindings::KeyCode::BackTab
                ),
        meta: modifiers.contains(KeyModifiers::META),
    })
}

#[cfg(test)]
mod tests {
    use poorgit_core::{Change, CommitOp};
    use poorgit_git::test_support::repo_with;
    use pretty_assertions::assert_eq;

    use super::*;

    fn test_sender(channel: UnboundedSender<(u64, Message)>) -> Sender {
        Sender {
            channel,
            terminal: mpsc::unbounded_channel().0,
            repo: 0,
        }
    }

    #[test]
    fn formats_the_finishing_line_for_pending_items() {
        assert_eq!(format_finishing(&["Commit".into()]), "finishing Commit");
        assert_eq!(
            format_finishing(&["Push topic".into(), "saving viewed files".into()]),
            "finishing Push topic, saving viewed files"
        );
    }

    #[test]
    fn reads_shift_from_a_capital_letter_pressed_with_another_modifier() {
        for (character, modifiers, expected) in [
            (
                'C',
                KeyModifiers::ALT | KeyModifiers::SHIFT,
                "<alt+shift+c>",
            ),
            ('C', KeyModifiers::ALT, "<alt+shift+c>"),
            ('c', KeyModifiers::ALT, "<alt+c>"),
            ('C', KeyModifiers::SHIFT, "C"),
        ] {
            let pressed = KeyEvent::new(KeyCode::Char(character), modifiers);
            assert_eq!(key(&pressed), Key::parse(expected));
        }
    }

    #[test]
    fn tells_a_key_that_is_held_from_one_pressed_again() -> Result<()> {
        let space = Key::parse("<space>").context("a key")?;
        let other = Key::parse("j").context("a key")?;
        let start = Instant::now();
        let mut last_key = LastKey::default();
        for (key, at, is_held) in [
            (space, 0, false),
            (space, 500, true),
            (space, 530, true),
            (space, 560, true),
            // Released, and held again.
            (space, 860, false),
            (space, 1310, true),
            (space, 1340, true),
            (other, 1370, false),
            // Pressed, and held soon after, which only the second wait for a repeat tells.
            (space, 1400, false),
            (space, 1700, true),
            (space, 2150, false),
            (space, 2180, true),
            (space, 2730, false),
            (space, 3280, false),
        ] {
            let message = last_key.press(key, start + Duration::from_millis(at));
            let repeats = matches!(message, Message::KeyRepeat(_));
            assert_eq!(repeats, is_held, "{key:?} at {at}ms");
        }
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
        assert_quits_during(|| {
            run_in_background(
                &test_sender(channel),
                shell::shell_command("sleep 3"),
                "sleep 3".into(),
            )
        })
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
            Symbols::default(),
            Files::default(),
        )?;
        // Holds the session's repository lock until TerminalFinished arrives.
        runner.run(Effect::Core(Command::Change(Change::Commit(
            CommitOp::InEditor {
                message: None,
                skip_hooks: false,
            },
        ))));
        let asked = runtime.block_on(async {
            tokio::time::timeout(Duration::from_secs(5), terminal_requests.recv()).await
        });
        assert!(matches!(asked, Ok(Some(_))), "{asked:?}");
        assert!(matches!(
            receiver.try_recv(),
            Ok((_, Message::Core(CoreEvent::QueueChanged(_))))
        ));
        let started = receiver.try_recv();
        assert!(
            matches!(
                started,
                Ok((_, Message::Core(CoreEvent::Started("Commit"))))
            ),
            "{started:?}"
        );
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
            run_in_background(
                &test_sender(channel),
                shell::shell_command(command),
                command.into(),
            );
            let message = receiver.blocking_recv();
            assert!(
                matches!(&message, Some((0, Message::Notice(text))) if text == notice),
                "{message:?}"
            );
        }
    }

    /// A runner of `repo` with the default config, whose messages go to `channel`.
    fn runner_sending(repo: Repo, channel: UnboundedSender<(u64, Message)>) -> Runner {
        let sender = test_sender(channel);
        let mut settings = Settings::default();
        // Without timers, which would need a runtime.
        settings.git.auto_refresh = false;
        settings.git.auto_fetch = false;
        let os = Arc::default();
        Runner {
            session: open_session(
                repo,
                settings.clone(),
                FetchTimes::default(),
                &sender,
                Arc::clone(&os),
            ),
            settings,
            fetched: FetchTimes::default(),
            sender,
            os,
            files: Files::default(),
        }
    }

    #[tokio::test]
    async fn tells_of_a_state_it_cannot_save() -> Result<()> {
        let (dir, repo) = repo_with("one\n", "one")?;
        let (channel, mut messages) = mpsc::unbounded_channel();
        let mut runner = Runner {
            files: Files {
                state: Some(dir.path().join("file1").join("state.yml")),
                ..Files::default()
            },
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
    async fn edits_a_config_whose_directory_is_yet_to_be_made() -> Result<()> {
        let (dir, repo) = repo_with("one\n", "one")?;
        let config = dir.path().join("made").join("config.yml");
        let (channel, mut messages) = mpsc::unbounded_channel();
        let mut runner = Runner {
            files: Files {
                config: Some(config.clone()),
                ..Files::default()
            },
            os: Arc::new(config::Os {
                edit: "edit {{filename}}".into(),
                edit_in_terminal: Some(true),
                ..config::Os::default()
            }),
            ..runner_sending(repo, channel)
        };
        runner.run(Effect::EditConfig);
        let message = tokio::time::timeout(Duration::from_secs(10), messages.recv());
        let (_, message) = message.await?.context("the runner went away")?;
        assert!(
            matches!(&message, Message::EditorFound(command) if command.contains("config.yml")),
            "{message:?}"
        );
        assert!(config.parent().is_some_and(Path::is_dir));
        Ok(())
    }

    #[tokio::test]
    async fn finds_the_repositories_it_remembers_opening() -> Result<()> {
        let (_other_dir, other) = repo_with("one\n", "one")?;
        let (_dir, repo) = repo_with("one\n", "one")?;
        let state = tempfile::tempdir()?;
        let state_path = state.path().join("state.yml");
        let (channel, mut messages) = mpsc::unbounded_channel();
        let recent = poorgit_git::RecentRepository {
            path: other.workdir().to_owned(),
            head: Some(other.head()?),
        };
        AppState::update(&state_path, |state| state.repository_opened(&recent.path))?;
        let mut runner = Runner {
            files: Files {
                state: Some(state_path),
                ..Files::default()
            },
            ..runner_sending(repo, channel)
        };
        runner.remember_opened();
        runner.run(Effect::FindRecentRepositories);
        let message = tokio::time::timeout(Duration::from_secs(10), messages.recv());
        let (_, message) = message.await?.context("the runner went away")?;
        assert!(
            matches!(&message, Message::RecentRepositoriesFound(Ok(found)) if *found == [recent]),
            "{message:?}"
        );
        Ok(())
    }

    #[tokio::test]
    async fn runs_a_shell_command_in_the_repository_and_remembers_it() -> Result<()> {
        let (dir, repo) = repo_with("one\n", "one")?;
        let state = tempfile::tempdir()?;
        let state_path = state.path().join("state.yml");
        let (channel, _messages) = mpsc::unbounded_channel();
        let runner = Runner {
            files: Files {
                state: Some(state_path.clone()),
                ..Files::default()
            },
            ..runner_sending(repo, channel)
        };
        let command = "echo made > made-here";
        runner
            .run_in_terminal(TerminalUser::Shell(command.into()), false)
            .await?;
        assert_eq!(
            std::fs::read_to_string(dir.path().join("made-here"))?,
            "made\n"
        );
        while AppState::load(&state_path)?.shell_commands != [command] {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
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

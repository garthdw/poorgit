mod consumers;
mod file_order;
mod log_graph;

use std::io::Read as _;
use std::path::Path;
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, anyhow};
use minijinja::{Environment, UndefinedBehavior};
use poorgit_config::{Background, ColorArg, DiffRenderer, DiffRendererKind, Git};
use poorgit_git::{DiffOptions, GitCommand, GitProgram};
use poorgit_platform::pty::{ProcessGroup, Pty};
use poorgit_platform::shell::{quote, sh_command, shell_command};
use poorgit_term::{DiffTerminal, Image, Row};
use serde::de::DeserializeOwned;

pub use consumers::{
    Consumer, Consumers, ConsumersRequest, ConsumersValues, consumers_command, find_consumers,
    next_depth, run_consumers_command,
};
pub use file_order::file_order;
pub use log_graph::LogGraph;

/// Where a render is going: the size of the main pane, and what a renderer's command template
/// can refer to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Values {
    pub width: u16,
    pub height: u16,
    /// The columns between tab stops, for output that leaves its tabs to the terminal.
    pub tab_width: u16,
    /// Whether rows wider than the pane are wrapped.
    pub wrap: bool,
    pub background: Background,
    pub diff_context: u32,
}

/// How git has to show the diff for `renderer` to draw it, or for git's own diff with none.
pub fn diff_options(renderer: Option<&DiffRenderer>, git: &Git) -> DiffOptions {
    let kind = renderer.map(|renderer| renderer.kind);
    DiffOptions {
        color: !matches!(
            renderer,
            Some(DiffRenderer {
                kind: DiffRendererKind::StdinFilter,
                color_arg: ColorArg::Never,
                ..
            })
        ),
        ext_diff: kind == Some(DiffRendererKind::ExtDiff),
        context: git.diff_context_size,
        rename_threshold: git.rename_similarity_threshold,
        ignore_whitespace: git.ignore_whitespace_in_diff_view,
        extra_args: match renderer {
            Some(renderer) if renderer.kind == DiffRendererKind::RawGit => renderer.args.clone(),
            _ => Vec::new(),
        },
        order: None,
    }
}

/// The renderer's command, with the values it refers to filled in.
pub fn resolve_command(renderer: &DiffRenderer, values: &Values) -> Result<String> {
    let color_scheme = match values.background {
        Background::Dark => "dark",
        Background::Light => "light",
    };
    let context = match renderer.kind {
        DiffRendererKind::StdinFilter => minijinja::context! {
            width => values.width,
            colorScheme => color_scheme,
            columnWidth => (i32::from(values.width) / 2 - 6),
        },
        DiffRendererKind::ExtDiff => minijinja::context! {
            width => values.width,
            colorScheme => color_scheme,
            diffContext => values.diff_context,
        },
        DiffRendererKind::RawGit => minijinja::context! {},
    };
    render_template("command", &renderer.command, context)
}

/// A probe has nothing to render, so any values do that a renderer accepts.
const PROBE_VALUES: Values = Values {
    width: 80,
    height: 24,
    tab_width: 4,
    wrap: true,
    background: Background::Dark,
    diff_context: 3,
};

/// Whether `renderer` says what each row shows, which is what lets a row be acted on. It is run
/// on empty input with `OSC1717=V1` and asked for its handshake, which comes first whatever the
/// diff, so the answer is the renderer's, known before it renders anything.
pub fn speaks_osc1717(renderer: &DiffRenderer, git: &GitProgram) -> bool {
    probe(renderer, git).is_ok_and(|output| osc1717e::is_spoken_in(&output))
}

fn probe(renderer: &DiffRenderer, git: &GitProgram) -> Result<Vec<u8>> {
    let files = tempfile::tempdir()?;
    let old = files.path().join("old");
    let new = files.path().join("new");
    std::fs::write(&old, "")?;
    std::fs::write(&new, "")?;
    let mut command = match renderer.kind {
        DiffRendererKind::StdinFilter => sh_command(&resolve_command(renderer, &PROBE_VALUES)?),
        DiffRendererKind::ExtDiff => {
            // An empty command means git's own diff.external, which can pick a driver per file
            // through .gitattributes: there is no one renderer to ask.
            let external = resolve_command(renderer, &PROBE_VALUES)?;
            anyhow::ensure!(!external.trim().is_empty(), "no external diff to ask");
            // Invoked as git invokes it, with diff.external's seven arguments.
            let mut command = sh_command(&format!("{external} \"$@\""));
            command
                .arg("sh")
                .arg("probe")
                .arg(&old)
                .args(["0000000", "100644"])
                .arg(&new)
                .args(["0000000", "100644"]);
            command
        }
        // git describes only the formats it can't be read back from, such as a word diff, and
        // its own diff with no arguments describes itself.
        DiffRendererKind::RawGit => {
            anyhow::ensure!(!renderer.args.is_empty(), "git's own diff needs no records");
            let mut command = git.command();
            command
                .args(["diff", "--no-index"])
                .args(&renderer.args)
                .arg(&old)
                .arg(&new);
            command
        }
    };
    // A renderer may object to having nothing to render; what it printed first is kept either
    // way.
    let output = command
        .env(osc1717e::ENV_VAR, osc1717e::ENV_VALUE)
        .stdin(std::process::Stdio::null())
        .output()?;
    Ok(output.stdout)
}

/// What a renderer's `entityStageCommand` or `entityPatchCommand` is asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EntityStagingValues<'a> {
    pub entity: &'a str,
    /// The change units to stage; none stages the whole entity.
    pub units: &'a [u32],
    /// Relative to the repo root.
    pub path: &'a str,
    /// The path before a rename, when unstaging a staged one.
    pub old_path: Option<&'a str>,
    /// Whether to take the entity out of the index rather than put it in.
    pub unstage: bool,
}

/// The patch an `entityPatchCommand` printed, and the warnings it gave with it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EntityPatch {
    pub patch: String,
    pub warnings: Vec<String>,
}

/// The lines starting with this that an entity staging command writes to stderr on success warn
/// of what it has put together; other lines are not warnings.
const WARNING_PREFIX: &str = "warning: ";

/// How a renderer stages an entity, its command filled in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EntityStagingCommand {
    /// An `entityStageCommand`, which changes the index itself.
    Stage(String),
    /// An `entityPatchCommand`, which prints a patch for `git apply --cached`.
    Patch(String),
}

/// `renderer`'s `entityStageCommand`, or else its `entityPatchCommand`, with `values` filled in.
/// The text values are quoted, since the command is run by a shell and an entity id or a path is
/// nobody's idea of a command.
pub fn entity_staging_command(
    renderer: &DiffRenderer,
    values: &EntityStagingValues,
) -> Result<EntityStagingCommand> {
    let units: Vec<String> = values.units.iter().map(u32::to_string).collect();
    let values = minijinja::context! {
        entity => quote(values.entity),
        path => quote(values.path),
        oldPath => values.old_path.map(quote).unwrap_or_default(),
        units => units.join(" "),
        staged => values.unstage,
        reverse => values.unstage,
    };
    if !renderer.entity_stage_command.trim().is_empty() {
        return Ok(EntityStagingCommand::Stage(render_template(
            "entityStageCommand",
            &renderer.entity_stage_command,
            values,
        )?));
    }
    anyhow::ensure!(
        !renderer.entity_patch_command.trim().is_empty(),
        "The diff renderer has no entityStageCommand or entityPatchCommand"
    );
    Ok(EntityStagingCommand::Patch(render_template(
        "entityPatchCommand",
        &renderer.entity_patch_command,
        values,
    )?))
}

/// The environment a renderer's command templates are filled in with, as lazygit's Go
/// templates: a misspelt value is an error rather than nothing, and a boolean is `true` or
/// `false` rather than minijinja's `True`.
fn template_environment() -> Environment<'static> {
    let mut environment = Environment::new();
    environment.set_undefined_behavior(UndefinedBehavior::Strict);
    environment.set_formatter(|out, state, value| {
        if value.kind() == minijinja::value::ValueKind::Bool {
            out.write_str(if value.is_true() { "true" } else { "false" })?;
            return Ok(());
        }
        minijinja::escape_formatter(out, state, value)
    });
    environment
}

/// The command `template`, the renderer's `name` setting, with `values` filled in.
fn resolve_setting(name: &str, template: &str, values: minijinja::Value) -> Result<String> {
    anyhow::ensure!(
        !template.trim().is_empty(),
        "The diff renderer has no {name}"
    );
    render_template(name, template, values)
}

/// `template`, the renderer's `name` setting, with `values` filled in.
fn render_template(name: &str, template: &str, values: minijinja::Value) -> Result<String> {
    template_environment()
        .render_str(template, values)
        .with_context(|| {
            if is_go_template(template) {
                format!(
                    "git.diffRenderers: templates are minijinja, not Go: write \
                     `{{% if x %}}…{{% else %}}…{{% endif %}}` and `{{{{ x }}}}` in the {name} \
                     {template:?}"
                )
            } else {
                format!("git.diffRenderers: can't use the {name} {template:?}")
            }
        })
}

/// Whether `template` has an action only Go templates have, as a lazygit setup carried over
/// would.
fn is_go_template(template: &str) -> bool {
    template.split("{{").skip(1).any(|action| {
        let action = action.trim_start_matches(['-', ' ']);
        let word = action
            .split(|c: char| c.is_whitespace() || c == '}')
            .next()
            .unwrap_or_default();
        word.starts_with('.') || ["if", "else", "end", "range", "with"].contains(&word)
    })
}

/// Runs `command`, a renderer's `name` setting resolved, in the user's shell in `workdir`, the
/// repo's root. A command that fails is reported with `reason` of its stderr.
fn run_command(
    name: &str,
    command: &str,
    workdir: &Path,
    reason: impl FnOnce(&str) -> &str,
) -> Result<std::process::Output> {
    let output = shell_command(command)
        .current_dir(workdir)
        .stdin(std::process::Stdio::null())
        .output()
        .with_context(|| format!("couldn't run {command}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let reason = match reason(stderr.trim()) {
            "" => output.status.to_string(),
            reason => reason.to_owned(),
        };
        return Err(anyhow!("The {name} failed: {reason}"));
    }
    Ok(output)
}

/// Runs `command`, a renderer's `name` setting resolved, in `workdir`, the repo's root, and reads
/// the `what` it prints as JSON. A command that fails is reported with the first line of its stderr.
fn run_json_command<T: DeserializeOwned>(
    name: &str,
    what: &str,
    command: &str,
    workdir: &Path,
) -> Result<T> {
    let output = run_command(name, command, workdir, |stderr| {
        stderr.lines().next().unwrap_or_default()
    })?;
    serde_json::from_slice(&output.stdout)
        .with_context(|| format!("The {name} didn't print the {what} as JSON"))
}

/// Runs `command`, an `entityPatchCommand` resolved, in `workdir`, the repo's root. A command
/// that fails is reported with what it says about it.
pub fn run_entity_patch_command(command: &str, workdir: &Path) -> Result<EntityPatch> {
    let output = run_command("entityPatchCommand", command, workdir, |stderr| stderr)?;
    Ok(EntityPatch {
        patch: String::from_utf8(output.stdout)
            .context("The entityPatchCommand printed a patch that isn't UTF-8")?,
        warnings: warnings(&output.stderr),
    })
}

/// Runs `command`, an `entityStageCommand` resolved, in `workdir`, the repo's root, and gives
/// the warnings it gave. A command that fails is reported with what it says about it.
pub fn run_entity_stage_command(command: &str, workdir: &Path) -> Result<Vec<String>> {
    let output = run_command("entityStageCommand", command, workdir, |stderr| stderr)?;
    Ok(warnings(&output.stderr))
}

fn warnings(stderr: &[u8]) -> Vec<String> {
    String::from_utf8_lossy(stderr)
        .lines()
        .filter_map(|line| line.trim().strip_prefix(WARNING_PREFIX))
        .map(str::to_owned)
        .collect()
}

/// Rows the renderer has printed since the last update.
#[derive(Debug)]
pub struct Update {
    /// The index of the first of `rows` in the whole rendering.
    pub from: usize,
    pub rows: Vec<Row>,
    /// The images it has sent, for placeholder cells in `rows` or in rows to come.
    pub images: Vec<Image>,
    /// The renderer has printed everything.
    pub done: bool,
}

impl Update {
    /// Takes in the update after it, which may go back over rows of this one or before it.
    fn extend(&mut self, next: Self) {
        self.rows.truncate(next.from.saturating_sub(self.from));
        self.from = self.from.min(next.from);
        self.rows.extend(next.rows);
        self.images.extend(next.images);
        self.done = next.done;
    }
}

/// How long what is read is gathered into one update. A renderer's output comes a line or so at a
/// time, and a frontend goes through all the rows read so far with each update.
const UPDATE_INTERVAL: Duration = Duration::from_millis(50);

/// A renderer running on a diff. It reads only as far as it is asked to, and stops when it is
/// dropped.
pub struct Render {
    shared: Arc<Shared>,
    /// git, and the renderer it runs.
    process_group: ProcessGroup,
}

struct Shared {
    state: Mutex<State>,
    changed: Condvar,
}

struct State {
    /// How many lines of the pane the rows read are to fill.
    rows_wanted: usize,
    cancelled: bool,
}

impl Render {
    /// Runs `diff` in a pty as `renderer` has it, or plainly for git's own diff, reading until
    /// it has `rows_wanted` rows, after `prefix`, terminal output drawn above it, and with
    /// `log_graph` drawn beside it if it is a log for one. What is read is
    /// handed to `on_update` from another thread, every `UPDATE_INTERVAL` at most while there is
    /// more to read.
    pub fn start(
        diff: GitCommand,
        prefix: Vec<u8>,
        log_graph: Option<LogGraph>,
        renderer: Option<&DiffRenderer>,
        values: &Values,
        rows_wanted: usize,
        mut on_update: impl FnMut(Result<Update>) + Send + 'static,
    ) -> Result<Self> {
        let mut command = diff.pty_command();
        for (key, value) in environment(renderer, values)? {
            match value {
                Some(value) => command.env(key, value),
                None => command.env_remove(key),
            }
        }
        let mut pty = Pty::spawn(command, values.height.max(1), values.width.max(1))
            .context("starting git diff")?;
        let shared = Arc::new(Shared {
            state: Mutex::new(State {
                rows_wanted,
                cancelled: false,
            }),
            changed: Condvar::new(),
        });
        let process_group = pty.process_group();
        std::thread::spawn({
            let shared = shared.clone();
            let columns = values.width.max(1);
            let (tab_width, wrap) = (values.tab_width, values.wrap);
            move || {
                // libghostty's terminal stays on the thread it was made on.
                match DiffTerminal::new(columns, tab_width, wrap) {
                    Ok(terminal) => {
                        read(&mut pty, terminal, &prefix, log_graph, &shared, on_update)
                    }
                    Err(error) => on_update(Err(error)),
                }
                if let Err(error) = pty.close() {
                    // Nothing waits on the render once it is read; the child is reaped either way.
                    drop(error);
                }
            }
        });
        Ok(Self {
            shared,
            process_group,
        })
    }

    /// Asks for the rendering to be read until it has `rows` rows, or to its end.
    pub fn read_until(&self, rows: usize) {
        let mut state = self.shared.lock();
        if rows > state.rows_wanted {
            state.rows_wanted = rows;
            self.shared.changed.notify_all();
        }
    }
}

impl Drop for Render {
    fn drop(&mut self) {
        self.shared.lock().cancelled = true;
        self.shared.changed.notify_all();
        // git may be blocked writing into the pty that nobody reads any more, and a pager it
        // started outlives it, holding the pty open.
        self.process_group.hang_up();
    }
}

impl Shared {
    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The variables a render sets in git's environment, `None` for one it removes.
fn environment(
    renderer: Option<&DiffRenderer>,
    values: &Values,
) -> Result<Vec<(String, Option<String>)>> {
    // Terminals name themselves in these, which a renderer could take to mean it can move the
    // cursor or ask for colours.
    let mut variables: Vec<(String, Option<String>)> = std::env::vars()
        .map(|(key, _)| key)
        .filter(|key| {
            key == "TERM_PROGRAM"
                || key == "TERM_PROGRAM_VERSION"
                || key == "TERMINAL_EMULATOR"
                || key == "TERMINAL_NAME"
                || key.starts_with("TERMINAL_VERSION_")
        })
        .map(|key| (key, None))
        .collect();
    let (mut stdin_filter, mut ext_diff) = (String::new(), String::new());
    if let Some(renderer) = renderer {
        match renderer.kind {
            DiffRendererKind::StdinFilter => stdin_filter = resolve_command(renderer, values)?,
            DiffRendererKind::ExtDiff => ext_diff = resolve_command(renderer, values)?,
            DiffRendererKind::RawGit => {}
        }
    }
    variables.extend([
        ("TERM".to_owned(), Some("dumb".to_owned())),
        ("COLUMNS".to_owned(), Some(values.width.to_string())),
        // Asks the renderer to say what each row shows, as OSC 1717 records.
        (
            osc1717e::ENV_VAR.to_owned(),
            Some(osc1717e::ENV_VALUE.to_owned()),
        ),
        // Set even when empty, so that git doesn't reach for the user's core.pager.
        ("GIT_PAGER".to_owned(), Some(stdin_filter)),
    ]);
    if terminal_places_images() {
        variables.push(("SEMDIFF_GRAPHICS".to_owned(), Some("kitty".to_owned())));
    }
    // An empty extDiff command leaves git's own diff.external to apply.
    if !ext_diff.is_empty() {
        variables.push(("GIT_EXTERNAL_DIFF".to_owned(), Some(ext_diff)));
    }
    Ok(variables)
}

/// Whether the terminal poorgit is in draws images where their placeholder cells are.
pub fn terminal_places_images() -> bool {
    shows_placed_images(|name| std::env::var(name).ok())
}

/// `terminal_places_images`, going by the environment `variable`s. `TERM_PROGRAM` isn't asked, as a terminal inside another, such as an
/// editor's, inherits it.
fn shows_placed_images(variable: impl Fn(&str) -> Option<String>) -> bool {
    let term = variable("TERM");
    matches!(term.as_deref(), Some("xterm-ghostty" | "xterm-kitty"))
        && ["TMUX", "ZELLIJ", "STY"]
            .iter()
            .all(|multiplexer| variable(multiplexer).is_none())
}

fn read(
    pty: &mut Pty,
    mut terminal: DiffTerminal,
    prefix: &[u8],
    mut log_graph: Option<LogGraph>,
    shared: &Shared,
    mut on_update: impl FnMut(Result<Update>),
) {
    if let Err(error) = terminal.write(prefix) {
        on_update(Err(error));
        return;
    }
    let mut buffer = vec![0; 64 * 1024];
    let mut heights: Vec<usize> = Vec::new();
    let mut height = 0;
    let mut pending: Option<Update> = None;
    let mut next_update = Instant::now();
    loop {
        let has_rows_wanted = height >= shared.lock().rows_wanted;
        let wait = next_update.saturating_duration_since(Instant::now());
        if let Some(update) =
            pending.take_if(|_| has_rows_wanted || wait.is_zero() || !pty.is_ready_within(wait))
        {
            on_update(Ok(update));
            next_update = Instant::now() + UPDATE_INTERVAL;
        }
        {
            let mut state = shared.lock();
            while !state.cancelled && height >= state.rows_wanted {
                state = shared
                    .changed
                    .wait(state)
                    .unwrap_or_else(PoisonError::into_inner);
            }
            if state.cancelled {
                return;
            }
        }
        let read = pty.read(&mut buffer).unwrap_or(0);
        // Dropping the render stops its renderer, which isn't the end of what it had to print.
        if shared.lock().cancelled {
            return;
        }
        let done = read == 0;
        let output = buffer.get(..read).unwrap_or_default();
        let written = match &mut log_graph {
            Some(graph) => {
                let lines = if done {
                    graph.finish()
                } else {
                    graph.draw(output)
                };
                lines.into_iter().try_for_each(|line| {
                    terminal.set_margin(line.margin)?;
                    terminal.write(&line.output)
                })
            }
            None => terminal.write(output),
        };
        let (from, rows) = match written.and_then(|()| terminal.read(done)) {
            Ok(read) => read,
            Err(error) => {
                if let Some(update) = pending {
                    on_update(Ok(update));
                }
                on_update(Err(error));
                return;
            }
        };
        height -= heights.drain(from..).sum::<usize>();
        height += rows.iter().map(Row::height).sum::<usize>();
        heights.extend(rows.iter().map(Row::height));
        let mut update = Update {
            from,
            rows,
            images: terminal.take_images(),
            done,
        };
        if let Some(mut earlier) = pending.take() {
            earlier.extend(update);
            update = earlier;
        }
        if done {
            on_update(Ok(update));
            return;
        }
        pending = Some(update);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use poorgit_git::test_support::{git, git_program, open_repo};
    use poorgit_git::{DiffSide, Repo, bstr::ByteSlice};
    use pretty_assertions::assert_eq;
    use std::path::Path;
    use std::sync::mpsc::{Receiver, channel};

    const WAIT: Duration = Duration::from_secs(10);

    /// A repository where `a` is modified.
    fn scratch() -> Result<(tempfile::TempDir, Repo)> {
        let dir = tempfile::tempdir()?;
        git(dir.path(), &["init", "-q"])?;
        std::fs::write(dir.path().join("a"), "one\n")?;
        git(dir.path(), &["add", "a"])?;
        git(dir.path(), &["commit", "-q", "-m", "one"])?;
        std::fs::write(dir.path().join("a"), "two\n")?;
        let repo = open_repo(dir.path())?;
        Ok((dir, repo))
    }

    fn values() -> Values {
        Values {
            width: 50,
            height: 10,
            tab_width: 4,
            wrap: true,
            background: Background::Dark,
            diff_context: 3,
        }
    }

    fn renderer(kind: DiffRendererKind, command: &str) -> DiffRenderer {
        DiffRenderer {
            kind,
            command: command.into(),
            ..DiffRenderer::default()
        }
    }

    fn start(
        repo: &Repo,
        prefix: &str,
        renderer: Option<&DiffRenderer>,
        rows_wanted: usize,
    ) -> Result<(Render, Receiver<Result<Update>>)> {
        let options = diff_options(renderer, &Git::default());
        let diff = repo.commands().diff_command(
            &["a".as_bytes().as_bstr()],
            DiffSide::Unstaged,
            &options,
        )?;
        let (sender, receiver) = channel();
        let render = Render::start(
            diff,
            prefix.into(),
            None,
            renderer,
            &values(),
            rows_wanted,
            move |update| {
                if sender.send(update).is_err() {
                    // The test has what it wanted.
                }
            },
        )?;
        Ok((render, receiver))
    }

    /// The rendering's rows as text, once it is done.
    fn rendered(receiver: &Receiver<Result<Update>>) -> Result<Vec<String>> {
        let mut rows: Vec<Row> = Vec::new();
        loop {
            let update = receiver.recv_timeout(WAIT)??;
            rows.truncate(update.from);
            rows.extend(update.rows);
            if update.done {
                return Ok(rows.iter().map(text).collect());
            }
        }
    }

    fn text(row: &Row) -> String {
        row.text.trim_end().to_owned()
    }

    #[test]
    fn renders_gits_own_diff_without_a_renderer() -> Result<()> {
        let (_dir, repo) = scratch()?;
        let (_render, receiver) = start(&repo, "", None, 100)?;
        let rows = rendered(&receiver)?;
        assert!(rows.contains(&"+two".to_owned()), "{rows:#?}");
        Ok(())
    }

    #[test]
    fn draws_the_prefix_above_the_diff() -> Result<()> {
        let (_dir, repo) = scratch()?;
        let (_render, receiver) = start(&repo, "\x1b[32mheader\x1b[m\r\n", None, 100)?;
        let rows = rendered(&receiver)?;
        assert_eq!(
            rows.get(..2),
            Some(&["header".to_owned(), "diff --git a/a b/a".to_owned()][..])
        );
        Ok(())
    }

    #[test]
    fn pipes_the_diff_through_a_stdin_filter() -> Result<()> {
        let (_dir, repo) = scratch()?;
        let filter = renderer(DiffRendererKind::StdinFilter, "sed 's/^/> /'");
        let (_render, receiver) = start(&repo, "", Some(&filter), 100)?;
        let rows = rendered(&receiver)?;
        assert!(rows.contains(&"> +two".to_owned()), "{rows:#?}");
        Ok(())
    }

    #[test]
    fn hands_on_the_images_a_renderer_sends() -> Result<()> {
        let (_dir, repo) = scratch()?;
        let image = r"\033_Ga=T,U=1,q=2,i=7;AAAA\033\\";
        let filter = renderer(
            DiffRendererKind::StdinFilter,
            &format!("cat >/dev/null; printf '{image}shown\\n'"),
        );
        let (_render, receiver) = start(&repo, "", Some(&filter), 100)?;
        let mut images = Vec::new();
        loop {
            let update = receiver.recv_timeout(WAIT)??;
            images.extend(update.images);
            if update.done {
                break;
            }
        }
        assert_eq!(
            images,
            [Image {
                id: 7,
                commands: b"\x1b_Ga=T,U=1,q=2,i=7;AAAA\x1b\\".to_vec(),
            }]
        );
        Ok(())
    }

    #[test]
    fn asks_for_images_only_where_the_terminal_places_them() {
        let shows = |variables: &[(&str, &str)]| {
            shows_placed_images(|name| {
                let (_, value) = variables.iter().find(|(key, _)| *key == name)?;
                Some((*value).to_owned())
            })
        };
        assert!(shows(&[("TERM", "xterm-ghostty")]));
        assert!(shows(&[("TERM", "xterm-kitty")]));
        assert!(!shows(&[]));
        assert!(!shows(&[
            ("TERM", "xterm-256color"),
            ("TERM_PROGRAM", "ghostty")
        ]));
        assert!(!shows(&[("TERM", "xterm-ghostty"), ("ZELLIJ", "0")]));
    }

    #[test]
    fn a_render_stopped_as_it_is_read_is_not_done() -> Result<()> {
        let (_dir, repo) = scratch()?;
        let slow = renderer(
            DiffRendererKind::StdinFilter,
            "cat >/dev/null; echo one; sleep 10",
        );
        let (render, receiver) = start(&repo, "", Some(&slow), 100)?;
        assert!(!receiver.recv_timeout(WAIT)??.done);
        drop(render);
        while let Ok(update) = receiver.recv_timeout(WAIT) {
            assert!(!update?.done);
        }
        Ok(())
    }

    #[test]
    fn tells_the_renderer_about_its_terminal() -> Result<()> {
        let (_dir, repo) = scratch()?;
        let filter = renderer(
            DiffRendererKind::StdinFilter,
            r#"cat >/dev/null; echo "$OSC1717 $TERM $COLUMNS {{ width }} {{ colorScheme }} {{ columnWidth }}""#,
        );
        let (_render, receiver) = start(&repo, "", Some(&filter), 100)?;
        assert_eq!(
            rendered(&receiver)?.first().map(String::as_str),
            Some("V1 dumb 50 50 dark 19")
        );
        Ok(())
    }

    #[test]
    fn hands_git_an_external_diff() -> Result<()> {
        let (_dir, repo) = scratch()?;
        let external = renderer(DiffRendererKind::ExtDiff, "echo external {{ diffContext }}");
        let (_render, receiver) = start(&repo, "", Some(&external), 100)?;
        let rows = rendered(&receiver)?;
        assert!(
            rows.iter().any(|row| row.starts_with("external 3 a ")),
            "{rows:#?}"
        );
        Ok(())
    }

    #[test]
    fn asks_a_stdin_filter_whether_it_speaks_osc_1717() {
        let speaking = renderer(
            DiffRendererKind::StdinFilter,
            r#"[ "$OSC1717" = V1 ] && printf '\033]1717;V1\a'; cat"#,
        );
        assert!(speaks_osc1717(&speaking, git_program()));
        assert!(!speaks_osc1717(
            &renderer(DiffRendererKind::StdinFilter, "cat"),
            git_program()
        ));
    }

    #[test]
    fn asks_an_external_diff_with_gits_arguments() {
        let speaking = renderer(
            DiffRendererKind::ExtDiff,
            r#"f() { [ $# = 7 ] && [ -f "$2" ] && printf '\033]1717;V1\a'; }; f"#,
        );
        assert!(speaks_osc1717(&speaking, git_program()));
        assert!(
            !speaks_osc1717(&renderer(DiffRendererKind::ExtDiff, ""), git_program()),
            "no one renderer to ask"
        );
    }

    #[test]
    fn asks_git_about_its_own_formats() {
        let raw = |args: &[&str]| DiffRenderer {
            kind: DiffRendererKind::RawGit,
            args: args.iter().map(ToString::to_string).collect(),
            ..DiffRenderer::default()
        };
        assert!(
            !speaks_osc1717(&raw(&[]), git_program()),
            "git's own diff needs no records"
        );
        assert!(!speaks_osc1717(&raw(&["--stat"]), git_program()));
    }

    #[test]
    fn rejects_a_misspelt_template_value() {
        let filter = renderer(DiffRendererKind::StdinFilter, "delta --width={{ widht }}");
        assert!(resolve_command(&filter, &values()).is_err());
    }

    #[test]
    fn says_a_go_template_is_to_be_rewritten() {
        for command in [
            "delta {{if gt .width 160}}--side-by-side{{end}}",
            "delta --width={{.width}}",
            "delta {{- if true }}x{{ else }}y{{ end }}",
        ] {
            let filter = renderer(DiffRendererKind::StdinFilter, command);
            let error = resolve_command(&filter, &values())
                .err()
                .map(|e| e.to_string());
            assert!(
                error.as_deref().is_some_and(|e| e.contains("minijinja")),
                "{command}: {error:?}"
            );
        }
        let filter = renderer(DiffRendererKind::StdinFilter, "delta {{ endless }}");
        let error = resolve_command(&filter, &values())
            .err()
            .map(|e| e.to_string());
        assert!(!error.unwrap_or_default().contains("minijinja"));
    }

    #[test]
    fn reads_only_as_far_as_it_is_asked() -> Result<()> {
        let (_dir, repo) = scratch()?;
        let filter = renderer(DiffRendererKind::StdinFilter, "cat >/dev/null; seq 100000");
        let (render, receiver) = start(&repo, "", Some(&filter), 20)?;
        let mut rows = 0;
        let mut wait = WAIT;
        while let Ok(update) = receiver.recv_timeout(wait) {
            wait = Duration::from_millis(500);
            let update = update?;
            assert!(!update.done, "read all of it");
            rows = update.from + update.rows.len();
        }
        assert!((20..100_000).contains(&rows), "{rows}");
        render.read_until(rows + 1000);
        let update = receiver.recv_timeout(WAIT)??;
        assert!(update.from + update.rows.len() > rows);
        Ok(())
    }

    #[test]
    fn gathers_what_is_printed_together_into_few_updates() -> Result<()> {
        let (_dir, repo) = scratch()?;
        let filter = renderer(DiffRendererKind::StdinFilter, "cat >/dev/null; seq 20000");
        let started = Instant::now();
        let (_render, receiver) = start(&repo, "", Some(&filter), usize::MAX)?;
        let mut rows = Vec::new();
        let mut updates = 0;
        loop {
            let update = receiver.recv_timeout(WAIT)??;
            updates += 1;
            rows.truncate(update.from);
            rows.extend(
                update
                    .rows
                    .into_iter()
                    .map(|row| row.text.trim_end().to_owned()),
            );
            if update.done {
                break;
            }
        }
        let expected: Vec<String> = (1..=20_000).map(|line| line.to_string()).collect();
        assert!(rows == expected, "{} rows", rows.len());
        // The first and last don't wait.
        let most = started.elapsed().as_millis() / UPDATE_INTERVAL.as_millis() + 2;
        assert!(updates <= most, "{updates} updates, at most {most}");
        Ok(())
    }

    #[test]
    fn hands_over_what_was_read_before_a_renderer_stalls() -> Result<()> {
        let (_dir, repo) = scratch()?;
        let filter = renderer(
            DiffRendererKind::StdinFilter,
            "cat >/dev/null; echo one; sleep 0.01; echo two; sleep 30",
        );
        let (_render, receiver) = start(&repo, "", Some(&filter), 100)?;
        let mut rows = 0;
        while rows < 2 {
            let update = receiver.recv_timeout(WAIT)??;
            rows = update.from + update.rows.len();
        }
        Ok(())
    }

    #[test]
    fn an_update_takes_in_the_one_after_it() {
        let update = |from, texts: &[&str]| Update {
            from,
            rows: texts.iter().map(|&text| Row::from(text)).collect(),
            images: Vec::new(),
            done: false,
        };
        let extended = |next: Update| {
            let mut first = update(5, &["a", "b"]);
            first.extend(next);
            let texts: Vec<String> = first.rows.into_iter().map(|row| row.text).collect();
            (first.from, texts.join(" "))
        };
        assert_eq!(extended(update(7, &["c"])), (5, "a b c".into()));
        assert_eq!(extended(update(6, &["c"])), (5, "a c".into()));
        assert_eq!(extended(update(3, &["c"])), (3, "c".into()));
    }

    #[test]
    fn stops_the_renderer_when_dropped() -> Result<()> {
        let (_dir, repo) = scratch()?;
        let filter = renderer(
            DiffRendererKind::StdinFilter,
            "cat >/dev/null; echo started; sleep 30",
        );
        let (render, receiver) = start(&repo, "", Some(&filter), 100)?;
        receiver.recv_timeout(WAIT)??;
        drop(render);
        // The reading thread lets go of its sender when it finishes.
        loop {
            match receiver.recv_timeout(WAIT) {
                Ok(_) => continue,
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return Ok(()),
                Err(timeout) => return Err(timeout.into()),
            }
        }
    }

    fn entity_patcher(command: &str) -> DiffRenderer {
        DiffRenderer {
            entity_patch_command: command.into(),
            ..DiffRenderer::default()
        }
    }

    /// `renderer`'s patch command with `values` filled in, or why there is none.
    fn entity_patch_command(
        renderer: &DiffRenderer,
        values: &EntityStagingValues,
    ) -> Result<String> {
        match entity_staging_command(renderer, values)? {
            EntityStagingCommand::Patch(command) => Ok(command),
            EntityStagingCommand::Stage(command) => Err(anyhow!("a stage command: {command}")),
        }
    }

    const SEMDIFF_PATCH: &str = "semdiff patch --entity {{ entity }}\
        {% if units %} --unit {{ units }}{% endif %}\
        {% if staged %} --staged --reverse{% endif %} -- {{ path }} {{ oldPath }}";

    #[test]
    fn fills_in_the_entity_patch_command_quoted() -> Result<()> {
        let values = EntityStagingValues {
            entity: "file1::fn::early;1",
            units: &[1, 2],
            path: "my file",
            old_path: None,
            unstage: false,
        };
        assert_eq!(
            entity_patch_command(&entity_patcher(SEMDIFF_PATCH), &values)?,
            "semdiff patch --entity \"file1::fn::early;1\" --unit 1 2 -- \"my file\" "
        );
        let unstage = EntityStagingValues {
            units: &[],
            old_path: Some("old"),
            unstage: true,
            ..values
        };
        assert_eq!(
            entity_patch_command(&entity_patcher(SEMDIFF_PATCH), &unstage)?,
            "semdiff patch --entity \"file1::fn::early;1\" --staged --reverse -- \"my file\" \"old\""
        );
        assert_eq!(
            entity_patch_command(&entity_patcher("x {{ staged }} {{ reverse }}"), &values)?,
            "x false false",
            "as lazygit writes them"
        );
        assert!(
            entity_patch_command(&entity_patcher(" "), &values).is_err(),
            "without a command"
        );
        assert!(
            entity_patch_command(&entity_patcher("x {{ entityId }}"), &values).is_err(),
            "a value it doesn't have"
        );
        Ok(())
    }

    #[test]
    fn prefers_the_entity_stage_command() -> Result<()> {
        let values = EntityStagingValues {
            entity: "file1::fn::early;1",
            units: &[1],
            path: "my file",
            old_path: Some("old"),
            unstage: true,
        };
        let renderer = DiffRenderer {
            entity_stage_command: "semdiff stage --entity {{ entity }} --unit {{ units }}\
                {% if staged %} --staged --reverse{% endif %} -- {{ path }} {{ oldPath }}"
                .into(),
            ..entity_patcher(SEMDIFF_PATCH)
        };
        assert_eq!(
            entity_staging_command(&renderer, &values)?,
            EntityStagingCommand::Stage(
                "semdiff stage --entity \"file1::fn::early;1\" --unit 1 --staged --reverse -- \
                 \"my file\" \"old\""
                    .into()
            )
        );
        assert_eq!(
            entity_staging_command(&DiffRenderer::default(), &values)
                .map_or_else(|error| error.to_string(), |_| "no error".into()),
            "The diff renderer has no entityStageCommand or entityPatchCommand"
        );
        Ok(())
    }

    #[test]
    fn runs_the_entity_stage_command_and_gives_its_warnings() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let warnings = run_entity_stage_command(
            "touch staged; echo 'warning: usesIntroduced: NINE is used by nothing staged' >&2; \
             echo 'also stages: file1::fn::early' >&2",
            dir.path(),
        )?;
        assert_eq!(warnings, ["usesIntroduced: NINE is used by nothing staged"]);
        assert!(dir.path().join("staged").exists(), "ran in the repo");
        let error = run_entity_stage_command("echo 'index.lock exists' >&2; exit 1", dir.path())
            .map_or_else(|error| error.to_string(), |_| "no error".into());
        assert_eq!(error, "The entityStageCommand failed: index.lock exists");
        Ok(())
    }

    #[test]
    fn runs_the_entity_patch_command_in_the_repo() -> Result<()> {
        let dir = tempfile::tempdir()?;
        std::fs::write(dir.path().join("patch"), "--- a/f\n+++ b/f\n")?;
        let patch = run_entity_patch_command(
            "cat patch; echo 'warning: usesIntroduced: NINE is used by nothing staged' >&2; \
             echo 'not a warning' >&2",
            dir.path(),
        )?;
        assert_eq!(
            patch,
            EntityPatch {
                patch: "--- a/f\n+++ b/f\n".into(),
                warnings: vec!["usesIntroduced: NINE is used by nothing staged".into()],
            }
        );
        Ok(())
    }

    #[test]
    fn reports_a_failing_entity_patch_command_with_its_stderr() {
        let error = |command| {
            run_entity_patch_command(command, Path::new("."))
                .map_or_else(|error| error.to_string(), |_| "no error".into())
        };
        assert_eq!(
            error("echo 'no patch for that' >&2; exit 1"),
            "The entityPatchCommand failed: no patch for that"
        );
        assert_eq!(
            error("exit 3"),
            "The entityPatchCommand failed: exit status: 3"
        );
    }
}

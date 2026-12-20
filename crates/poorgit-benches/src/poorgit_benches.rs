//! A Benches plugin that shows a repository's changes in a panel, kept current by a poorgit-core
//! `Session` for each open panel, whose rows stage and unstage files and show their diffs.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use anyhow::{Context, Result, bail};
use benches_plugin::{
    Answer, Badge, Effect, Enter, Method, PanelButton, PanelDetail, PanelRow, PanelSection,
    PanelUpdate, PanelView, Request, StyledLine, TextColor, TextStyle, Tone, push, serve,
};
use libghostty_vt::style::{Style, StyleColor};
use poorgit_config as config;
use poorgit_core::{Command, DiffRequest, Event, FetchTimes, Session, Settings, Snapshot, Source};
use poorgit_git::bstr::ByteSlice;
use poorgit_git::{DiffSide, File, Head, Repo};
use serde_json::{Value, json};
use tokio::runtime::Runtime;

/// The render slot of a panel's diff.
const DIFF_SLOT: usize = 0;
/// How many rows of a diff are shown, as each view carries them all.
const DIFF_ROWS: usize = 5000;
const MIN_COLUMNS: u16 = 20;

struct Panel {
    session: Session,
    shown: Arc<Mutex<Shown>>,
    runtime: Runtime,
}

impl Panel {
    fn send(&self, command: Command) {
        // `Session::send` spawns onto the runtime it finds on the calling thread.
        let _runtime = self.runtime.enter();
        self.session.send(command);
    }
}

/// What a panel shows, which each change pushes whole.
struct Shown {
    panel: u64,
    /// The files the last refresh found, which staging names.
    files: Vec<File>,
    list: PanelView,
    diff: Option<Diff>,
    /// The view pushed last, as a timed refresh that finds nothing new would send it again.
    pushed: Option<PanelView>,
}

/// The selected file's diff, as far as it has been rendered.
struct Diff {
    request: DiffRequest,
    title: String,
    lines: Vec<StyledLine>,
}

impl Shown {
    fn push(&mut self) {
        let detail = self.diff.as_ref().map(|diff| PanelDetail {
            title: diff.title.clone(),
            lines: diff.lines.clone(),
        });
        let view = PanelView {
            detail,
            ..self.list.clone()
        };
        if self.pushed.as_ref() == Some(&view) {
            return;
        }
        let update = PanelUpdate {
            panel: self.panel,
            view,
        };
        if let Err(error) = push(&update) {
            eprintln!("push panel {}: {error}", self.panel);
        }
        self.pushed = Some(update.view);
    }
}

fn main() -> std::io::Result<()> {
    let panels = Mutex::new(HashMap::new());
    serve(|request, _| {
        answer(request, &panels).unwrap_or_else(|error| Answer::Error(format!("{error:#}")))
    })
}

fn answer(request: &Request, panels: &Mutex<HashMap<u64, Panel>>) -> Result<Answer> {
    match request.method {
        Method::Open => {
            let project = request.context.project.as_ref();
            let root = &project.context("No project to show the changes of")?.root;
            let panel = open(request.id, root)?;
            lock(panels).insert(request.id, panel);
        }
        Method::Close => {
            let panel = request.panel.and_then(|id| lock(panels).remove(&id));
            drop(panel);
        }
        Method::Invoke => {
            let id = request.panel.context("Not asked from a panel")?;
            let panels = lock(panels);
            let panel = panels.get(&id).context("The panel is closed")?;
            match request.contribution.as_str() {
                "toggle" => {
                    let file = changed_file(panel, request)?;
                    panel.send(Command::ToggleStaged(vec![file]));
                }
                "show" => show_diff(panel, request)?,
                "stage_all" => panel.send(Command::StageAll),
                other => bail!("No action “{other}”"),
            }
        }
        Method::Query | Method::Cancel => bail!("poorgit only keeps panels"),
    }
    Ok(Answer::Effects(Vec::new()))
}

/// The changed file a row's `data` names.
fn changed_file(panel: &Panel, request: &Request) -> Result<File> {
    let path = (request.data.as_ref())
        .and_then(|data| data.get("path"))
        .and_then(Value::as_str)
        .context("No file named")?;
    lock(&panel.shown)
        .files
        .iter()
        .find(|file| file.path == path.as_bytes())
        .cloned()
        .with_context(|| format!("{path} has no changes now"))
}

/// Starts rendering the diff of a row's file, on the side its section shows, replacing the one
/// shown.
fn show_diff(panel: &Panel, request: &Request) -> Result<()> {
    let file = changed_file(panel, request)?;
    let staged = (request.data.as_ref())
        .and_then(|data| data.get("staged"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let side = if staged {
        DiffSide::Staged
    } else if file.is_untracked() {
        DiffSide::Untracked
    } else {
        DiffSide::Unstaged
    };
    let path = file.path.to_str_lossy().into_owned();
    let request = DiffRequest {
        path: file.path.clone(),
        paths: Arc::from([file.path]),
        source: Source::Side(side),
        renderer: None,
        columns: request.columns.unwrap_or(80).max(MIN_COLUMNS),
        rows: 40,
        context: config::Git::default().diff_context_size,
        ignore_whitespace: false,
    };
    lock(&panel.shown).diff = Some(Diff {
        request: request.clone(),
        title: format!("{path} ({})", if staged { "staged" } else { "unstaged" }),
        lines: Vec::new(),
    });
    panel.send(Command::Render {
        slot: DIFF_SLOT,
        request,
        rows_wanted: DIFF_ROWS,
    });
    Ok(())
}

/// Opens a session on the repository at `root`, pushing the panel's view on every refresh and
/// once the selected file's diff has rendered.
fn open(panel: u64, root: &Path) -> Result<Panel> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_time()
        .build()
        .context("start a runtime")?;
    let repo = Repo::open(root)?;
    let settings = Settings {
        features: config::Features {
            pull_requests: false,
            reviews: false,
            agents: false,
            consumers: false,
        },
        wrap_diffs: false,
        ..Settings::default()
    };
    let shown = Arc::new(Mutex::new(Shown {
        panel,
        files: Vec::new(),
        list: PanelView::default(),
        diff: None,
        pushed: None,
    }));
    let session = {
        let _runtime = runtime.enter();
        let (shown, root) = (shown.clone(), root.to_owned());
        Session::open(repo, settings, FetchTimes::default(), move |event| {
            let mut shown = lock(&shown);
            match event {
                Event::Refreshed(Ok(snapshot)) => {
                    shown.list = view(&snapshot, &root);
                    shown.files = snapshot.files;
                }
                Event::Refreshed(Err(error))
                | Event::Staged(Err(error))
                | Event::StagedAll(Err(error)) => {
                    shown.list.status = Some(format!("✗ {error}"));
                }
                Event::Rendered {
                    slot: DIFF_SLOT,
                    request,
                    update,
                } => {
                    let Some(diff) = (shown.diff.as_mut()).filter(|diff| diff.request == request)
                    else {
                        return;
                    };
                    match update {
                        Ok(update) => {
                            diff.lines.truncate(update.from);
                            diff.lines.extend(update.rows.iter().map(styled_line));
                            // Each push carries the whole diff, so wait for all of it.
                            if !update.done && diff.lines.len() < DIFF_ROWS {
                                return;
                            }
                        }
                        Err(error) => diff.lines = vec![plain(&format!("✗ {error}"))],
                    }
                }
                _ => return,
            }
            shown.push();
        })
    };
    Ok(Panel {
        session,
        shown,
        runtime,
    })
}

fn view(snapshot: &Snapshot, root: &Path) -> PanelView {
    let branch = match &snapshot.head {
        Head::Branch(name) => name.clone(),
        Head::Detached(hash) => format!("detached at {hash}"),
    };
    let [staged, unstaged]: [Vec<PanelRow>; 2] = [0, 1].map(|side| {
        (snapshot.files.iter())
            .filter_map(|file| file_row(file, side))
            .collect()
    });
    let poorgit = PanelButton {
        label: "poorgit".to_owned(),
        data: None,
        enter: Enter::Effects(vec![Effect::OpenTab {
            title: "poorgit".to_owned(),
            command: Some("poorgit".to_owned()),
            cwd: Some(PathBuf::from(root)),
        }]),
    };
    let stage_all = PanelButton {
        label: "Stage all".to_owned(),
        data: None,
        enter: Enter::Invoke {
            invoke: "stage_all".to_owned(),
        },
    };
    PanelView {
        status: Some(branch),
        sections: vec![
            PanelSection {
                title: format!("Staged ({})", staged.len()),
                action: Some(poorgit),
                rows: staged,
            },
            PanelSection {
                title: format!("Changes ({})", unstaged.len()),
                action: (!unstaged.is_empty()).then_some(stage_all),
                rows: unstaged,
            },
        ],
        detail: None,
    }
}

/// The file's row on the index's side (0) or the working tree's (1), if it has changes there.
fn file_row(file: &File, side: usize) -> Option<PanelRow> {
    let [index, worktree] = file.short_status;
    let status = if side == 0 { index } else { worktree };
    if status == b' ' || (side == 0 && status == b'?') {
        return None;
    }
    let conflicted = matches!(
        (index, worktree),
        (b'U', _) | (_, b'U') | (b'A', b'A') | (b'D', b'D')
    );
    let tone = match status {
        _ if conflicted => Tone::Conflict,
        b'A' | b'?' => Tone::Added,
        b'D' => Tone::Removed,
        _ => Tone::Changed,
    };
    let path = file.path.to_str_lossy().into_owned();
    let (folder, name) = match path.rsplit_once('/') {
        Some((folder, name)) => (Some(folder.to_owned()), name.to_owned()),
        None => (None, path.clone()),
    };
    Some(PanelRow {
        key: path.clone(),
        label: name,
        detail: folder,
        badge: Some(Badge {
            text: char::from(status).to_string(),
            tone,
        }),
        depth: 0,
        data: Some(json!({ "path": path, "staged": side == 0 })),
        enter: Some(Enter::Invoke {
            invoke: "toggle".to_owned(),
        }),
        select: Some(Enter::Invoke {
            invoke: "show".to_owned(),
        }),
    })
}

/// A rendered row as one line, as diffs render unwrapped, with the styles of its text.
fn styled_line(row: &poorgit_term::Row) -> StyledLine {
    let mut line = StyledLine::default();
    for (text, format) in row.line(0) {
        let start = line.text.len();
        line.text.push_str(text);
        if let Some(style) = text_style(format.style, start, line.text.len()) {
            line.styles.push(style);
        }
    }
    line
}

fn text_style(style: Style, start: usize, end: usize) -> Option<TextStyle> {
    let (fg, bg) = if style.inverse {
        (style.bg_color, style.fg_color)
    } else {
        (style.fg_color, style.bg_color)
    };
    let style = TextStyle {
        start,
        end,
        fg: text_color(fg),
        bg: text_color(bg),
        bold: style.bold,
        italic: style.italic,
    };
    let plain = style.fg.is_none() && style.bg.is_none() && !style.bold && !style.italic;
    (!plain).then_some(style)
}

fn text_color(color: StyleColor) -> Option<TextColor> {
    match color {
        StyleColor::None => None,
        StyleColor::Palette(index) => Some(TextColor::Palette(index.0)),
        StyleColor::Rgb(rgb) => Some(TextColor::Rgb([rgb.r, rgb.g, rgb.b])),
    }
}

fn plain(text: &str) -> StyledLine {
    StyledLine {
        text: text.to_owned(),
        styles: Vec::new(),
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

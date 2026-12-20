//! A Benches plugin that shows a repository's changes in a panel, kept current by a poorgit-core
//! `Session` for each open panel, whose rows stage and unstage files.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use anyhow::{Context, Result, bail};
use benches_plugin::{
    Answer, Badge, Effect, Enter, Method, PanelButton, PanelRow, PanelSection, PanelUpdate,
    PanelView, Request, Tone, push, serve,
};
use poorgit_config as config;
use poorgit_core::{Command, Event, FetchTimes, Session, Settings, Snapshot};
use poorgit_git::bstr::ByteSlice;
use poorgit_git::{File, Head, Repo};
use serde_json::{Value, json};
use tokio::runtime::Runtime;

struct Panel {
    session: Session,
    /// The files the last refresh found, which staging names.
    files: Arc<Mutex<Vec<File>>>,
    runtime: Runtime,
}

impl Panel {
    fn send(&self, command: Command) {
        // `Session::send` spawns onto the runtime it finds on the calling thread.
        let _runtime = self.runtime.enter();
        self.session.send(command);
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
                    let path = (request.data.as_ref())
                        .and_then(|data| data.get("path"))
                        .and_then(Value::as_str)
                        .context("No file to stage")?;
                    let file = lock(&panel.files)
                        .iter()
                        .find(|file| file.path == path.as_bytes())
                        .cloned()
                        .with_context(|| format!("{path} has no changes now"))?;
                    panel.send(Command::ToggleStaged(vec![file]));
                }
                "stage_all" => panel.send(Command::StageAll),
                other => bail!("No action “{other}”"),
            }
        }
        Method::Query | Method::Cancel => bail!("poorgit only keeps panels"),
    }
    Ok(Answer::Effects(Vec::new()))
}

/// Opens a session on the repository at `root`, pushing the panel's view on every refresh.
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
        ..Settings::default()
    };
    let files = Arc::new(Mutex::new(Vec::new()));
    // A timed refresh that finds nothing new would otherwise send the same view again.
    let pushed = Mutex::new(None);
    let session = {
        let _runtime = runtime.enter();
        let (files, root) = (files.clone(), root.to_owned());
        Session::open(repo, settings, FetchTimes::default(), move |event| {
            let view = match event {
                Event::Refreshed(Ok(snapshot)) => {
                    *lock(&files) = snapshot.files.clone();
                    view(&snapshot, &root)
                }
                Event::Refreshed(Err(error))
                | Event::Staged(Err(error))
                | Event::StagedAll(Err(error)) => PanelView {
                    status: Some(format!("✗ {error}")),
                    ..PanelView::default()
                },
                _ => return,
            };
            let mut pushed = lock(&pushed);
            if pushed.as_ref() == Some(&view) {
                return;
            }
            if let Err(error) = push(&PanelUpdate {
                panel,
                view: view.clone(),
            }) {
                eprintln!("push panel {panel}: {error}");
            }
            *pushed = Some(view);
        })
    };
    Ok(Panel {
        session,
        files,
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
        data: Some(json!({ "path": path })),
        enter: Some(Enter::Invoke {
            invoke: "toggle".to_owned(),
        }),
    })
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

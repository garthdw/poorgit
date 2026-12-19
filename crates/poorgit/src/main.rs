use std::ffi::{OsStr, OsString};
use std::os::unix::ffi::OsStrExt as _;
use std::path::PathBuf;

use anyhow::{Result, bail};
use poorgit_git::Repo;

/// What git has commands it runs, such as an alias, take for the repository to use. poorgit finds
/// its own by path, and runs git in others too.
const INHERITED_REPOSITORY: [&str; 10] = [
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_COMMON_DIR",
    "GIT_DIR",
    "GIT_GRAFT_FILE",
    "GIT_IMPLICIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_OBJECT_DIRECTORY",
    "GIT_PREFIX",
    "GIT_SHALLOW_FILE",
    "GIT_WORK_TREE",
];

const USAGE: &str = "usage: poorgit [--version | [--use-config-dir <dir>] [path]]";

struct Args {
    config_dir: Option<PathBuf>,
    path: PathBuf,
}

/// The value `arg` gives the option it names, if it is one of `names`: in the next argument, or
/// after an `=`.
fn option_value(
    arg: &OsStr,
    names: &[&str],
    args: &mut impl Iterator<Item = OsString>,
) -> Option<OsString> {
    names
        .iter()
        .find_map(|name| match arg.as_bytes().strip_prefix(name.as_bytes())? {
            [] => Some(args.next().unwrap_or_default()),
            [b'=', value @ ..] => Some(OsStr::from_bytes(value).to_owned()),
            _ => None,
        })
}

fn parse_args(mut args: impl Iterator<Item = OsString>) -> Result<Args> {
    let mut config_dir = None;
    let mut path = None;
    while let Some(arg) = args.next() {
        match option_value(&arg, &["--use-config-dir", "-ucd"], &mut args) {
            Some(dir) if !dir.is_empty() => config_dir = Some(dir.into()),
            None if path.is_none() => path = Some(arg.into()),
            _ => bail!(USAGE),
        }
    }
    Ok(Args {
        config_dir,
        path: path.unwrap_or_else(|| PathBuf::from(".")),
    })
}

fn main() -> Result<()> {
    let mut args = std::env::args_os().skip(1);
    let first = args.next();
    // Run by git as the sequence editor of a rebase poorgit started.
    if first.as_deref() == Some(poorgit_git::EDIT_TODO_ARG.as_ref()) {
        let Some(todo_file) = args.next() else {
            bail!("usage: poorgit {} <todo file>", poorgit_git::EDIT_TODO_ARG);
        };
        return poorgit_git::edit_todo_file(todo_file.as_ref());
    }
    if first.as_deref() == Some("--version".as_ref()) {
        println!("poorgit {}", poorgit_ui::VERSION);
        return Ok(());
    }
    let Args { config_dir, path } = parse_args(first.into_iter().chain(args))?;
    for name in INHERITED_REPOSITORY {
        // SAFETY: no other thread has been started yet.
        unsafe { std::env::remove_var(name) };
    }
    let config = match poorgit_config::config_path(config_dir.as_deref()) {
        Some(config_path) => poorgit_config::load(&config_path)?,
        None => poorgit_ui::Loaded::default(),
    };
    let git = &config.config.git.path;
    if !git.is_empty() {
        poorgit_git::use_git(git)?;
    }
    run(
        Repo::open(&path)?,
        config,
        poorgit_config::AppState::path(config_dir.as_deref()),
    )
}

#[tokio::main]
async fn run(repo: Repo, config: poorgit_ui::Loaded, state_path: Option<PathBuf>) -> Result<()> {
    poorgit_ui::run(repo, config, state_path).await
}

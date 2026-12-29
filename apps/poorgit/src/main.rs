use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};

use anyhow::{Result, bail};
use poorgit_config::ScreenMode;
use poorgit_git::{GitProgram, Repo};

/// The release's version, or the commit that any other build is from, as `build.rs` finds it. Kept
/// out of the libraries, which every commit would otherwise build again.
const VERSION: &str = env!("POORGIT_VERSION");

const USAGE: &str = "usage: poorgit [--version | [--use-config-dir <dir>] \
                     [--screen-mode normal|half|full] [path]]";

struct Args {
    config_dir: Option<PathBuf>,
    /// The screen mode to start in, over `gui.screenMode`.
    screen_mode: Option<ScreenMode>,
    path: PathBuf,
}

/// The value `arg` gives the option it names, if it is one of `names`: in the next argument, or
/// after an `=`.
fn option_value(
    arg: &OsStr,
    names: &[&str],
    args: &mut impl Iterator<Item = OsString>,
) -> Option<OsString> {
    names.iter().find_map(
        |name| match arg.as_encoded_bytes().strip_prefix(name.as_bytes())? {
            [] => Some(args.next().unwrap_or_default()),
            // SAFETY: `value` is the rest of an `OsStr` split right after an `=`.
            [b'=', value @ ..] => {
                Some(unsafe { OsStr::from_encoded_bytes_unchecked(value) }.to_owned())
            }
            _ => None,
        },
    )
}

fn parse_args(mut args: impl Iterator<Item = OsString>) -> Result<Args> {
    let mut config_dir = None;
    let mut screen_mode = None;
    let mut path = None;
    while let Some(arg) = args.next() {
        if let Some(mode) = option_value(&arg, &["--screen-mode", "-sm"], &mut args) {
            let Some(mode) = mode.to_str().and_then(ScreenMode::from_arg) else {
                bail!(USAGE);
            };
            screen_mode = Some(mode);
            continue;
        }
        match option_value(&arg, &["--use-config-dir", "-ucd"], &mut args) {
            Some(dir) if !dir.is_empty() => config_dir = Some(dir.into()),
            None if path.is_none() => path = Some(arg.into()),
            _ => bail!(USAGE),
        }
    }
    Ok(Args {
        config_dir,
        screen_mode,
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
        println!("poorgit {VERSION}");
        return Ok(());
    }
    let Args {
        config_dir,
        screen_mode,
        path,
    } = parse_args(first.into_iter().chain(args))?;
    let mut config: poorgit_ui::Loaded = poorgit_core::load_config(config_dir.as_deref())?;
    if let Some(screen_mode) = screen_mode {
        config.config.gui.screen_mode = screen_mode;
    }
    let git = GitProgram::configured(&config.config.git.path)?;
    run(Repo::open(&path, &git)?, config, config_dir.as_deref())
}

#[tokio::main]
async fn run(repo: Repo, config: poorgit_ui::Loaded, config_dir: Option<&Path>) -> Result<()> {
    poorgit_ui::run(repo, config, config_dir, VERSION).await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Result<Args> {
        parse_args(args.iter().map(OsString::from))
    }

    #[test]
    fn takes_the_screen_mode_to_start_in() -> Result<()> {
        assert_eq!(parse(&[])?.screen_mode, None);
        assert_eq!(
            parse(&["--screen-mode", "half"])?.screen_mode,
            Some(ScreenMode::Half)
        );
        assert_eq!(
            parse(&["-sm=full", "repo"])?.screen_mode,
            Some(ScreenMode::Full)
        );
        assert_eq!(parse(&["-sm=full", "repo"])?.path, PathBuf::from("repo"));
        assert!(parse(&["--screen-mode", "huge"]).is_err());
        assert!(parse(&["--screen-mode"]).is_err());
        Ok(())
    }
}

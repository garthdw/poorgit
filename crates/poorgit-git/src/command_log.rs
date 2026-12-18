//! The git commands poorgit runs that change something, for its command log, as lazygit's
//! `LogCommand` shows them, and what those that take a while print as they run, as lazygit's
//! `cmdWriter` streams it. Reads aren't logged, as lazygit runs its reads `DontLog`: they say
//! nothing about what poorgit did, and a refresh would bury the rest under them.

use std::ffi::OsStr;
use std::sync::{LazyLock, RwLock};

use regex::Regex;

use crate::display_args;

/// What goes in the command log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Logged {
    /// A git command, as a shell would show it.
    Command(String),
    /// More of what the command logged last has printed, carriage returns and all.
    Output(String),
}

type Sink = Box<dyn Fn(Logged) + Send + Sync>;

/// Where logged commands go: the UI's command log, once it has set it.
static SINK: RwLock<Option<Sink>> = RwLock::new(None);

/// Sends each logged command and its output to `sink` from now on.
pub fn set(sink: impl Fn(Logged) + Send + Sync + 'static) {
    let mut current = SINK
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    *current = Some(Box::new(sink));
}

/// Sends `logged` to the sink set with [`set`], if any.
pub fn log(logged: Logged) {
    send(logged);
}

fn send(logged: Logged) {
    let sink = SINK
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(sink) = sink.as_ref() {
        sink(logged);
    }
}

/// Logs git run with `args`, unless it only reads.
pub(crate) fn command(args: &[impl AsRef<OsStr>]) {
    if !reads(args) {
        send(Logged::Command(format!("git {}", display_args(args))));
    }
}

/// What a command prints, logged as it prints it, a line at a time so that what is masked
/// (`masked`) isn't split, and nor is a character.
pub(crate) struct Output {
    logged: bool,
    pending: Vec<u8>,
}

impl Output {
    /// The output of git run with `args`, logged if `logged` and the command is.
    pub(crate) fn new(args: &[impl AsRef<OsStr>], logged: bool) -> Self {
        Self {
            logged: logged && !reads(args),
            pending: Vec::new(),
        }
    }

    /// Logs the lines `chunk` completes, with `secrets` masked.
    pub(crate) fn write(&mut self, chunk: &[u8], secrets: &[String]) {
        if let Some(lines) = self.completed_lines(chunk) {
            send(Logged::Output(masked(&lines, secrets)));
        }
    }

    fn completed_lines(&mut self, chunk: &[u8]) -> Option<String> {
        if !self.logged {
            return None;
        }
        self.pending.extend_from_slice(chunk);
        let end = self
            .pending
            .iter()
            .rposition(|&byte| matches!(byte, b'\n' | b'\r'))?;
        let lines: Vec<u8> = self.pending.drain(..=end).collect();
        Some(plain(&String::from_utf8_lossy(&lines)))
    }

    /// Logs what is left once the command has exited.
    pub(crate) fn finish(mut self, secrets: &[String]) {
        if self.logged && !self.pending.is_empty() {
            let rest = std::mem::take(&mut self.pending);
            send(Logged::Output(masked(
                &plain(&String::from_utf8_lossy(&rest)),
                secrets,
            )));
        }
    }
}

/// The escape sequences a terminal takes rather than shows, such as colours and links.
static ESCAPES: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"\x1b(?:\[[0-?]*[ -/]*[@-~]|\][^\x07\x1b]*(?:\x07|\x1b\\))").ok());

/// `text` without its escape sequences: git and its hooks print them, as they run in a pty.
pub(crate) fn plain(text: &str) -> String {
    match ESCAPES.as_ref() {
        Some(escapes) => escapes.replace_all(text, "").into_owned(),
        None => text.to_owned(),
    }
}

/// `text` with each of `secrets` starred out.
pub(crate) fn masked(text: &str, secrets: &[String]) -> String {
    secrets.iter().fold(text.to_owned(), |text, secret| {
        text.replace(secret, &"*".repeat(secret.chars().count()))
    })
}

/// Whether git run with `args` only reads, by its subcommand and, where that does both, what it
/// is asked to do.
fn reads(args: &[impl AsRef<OsStr>]) -> bool {
    let args: Vec<&str> = args
        .iter()
        .filter_map(|arg| arg.as_ref().to_str())
        .collect();
    // Options before the subcommand, such as `-c name=value`.
    let mut rest = args.iter().copied();
    let subcommand = loop {
        match rest.next() {
            Some("-c" | "-C" | "--git-dir" | "--work-tree") => {
                rest.next();
            }
            Some(option) if option.starts_with('-') => {}
            other => break other,
        }
    };
    let rest: Vec<&str> = rest.collect();
    let has = |flags: &[&str]| rest.iter().any(|arg| flags.contains(arg));
    let first = rest.first().copied();
    match subcommand {
        None => true,
        Some(
            "rev-parse" | "diff" | "diff-tree" | "diff-index" | "diff-files" | "show" | "log"
            | "cat-file" | "ls-files" | "ls-tree" | "ls-remote" | "for-each-ref" | "show-ref"
            | "merge-base" | "rev-list" | "status" | "check-attr" | "check-ignore" | "name-rev"
            | "describe" | "var" | "grep" | "blame" | "shortlog" | "merge-file" | "version",
        ) => true,
        // Without `-u`, poorgit only reads trees into an index of its own.
        Some("read-tree") => !has(&["-u"]),
        Some("config") => has(&[
            "--get",
            "--get-all",
            "--get-regexp",
            "--get-urlmatch",
            "-l",
            "--list",
        ]),
        Some("stash") => matches!(first, Some("list" | "show")),
        Some("remote") => matches!(first, None | Some("-v" | "get-url" | "show")),
        Some("worktree") => first == Some("list"),
        Some("sparse-checkout") => matches!(first, Some("list" | "check-rules")),
        Some("submodule") => matches!(first, Some("status" | "summary")),
        Some("reflog") => matches!(first, None | Some("show" | "exists")),
        Some("branch") => has(&["--list", "-l", "--show-current", "--contains", "--merged"]),
        Some("tag") => has(&["--list", "-l", "--contains", "--points-at"]),
        Some("symbolic-ref") => rest.iter().filter(|arg| !arg.starts_with('-')).count() < 2,
        Some("hook") => first == Some("list"),
        Some(_) => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn logs_what_changes_something_and_not_what_only_reads() {
        let read = |args: &[&str]| reads(args);
        for args in [
            &["rev-parse", "HEAD"][..],
            &["-c", "core.quotepath=false", "diff", "--no-color"],
            &["config", "--get", "commit.gpgSign"],
            &["stash", "list"],
            &["sparse-checkout", "check-rules", "-z"],
            &["remote", "get-url", "origin"],
            &["symbolic-ref", "HEAD"],
            &["show", "c0:a"],
            &["read-tree", "HEAD"],
            &["hook", "list", "pre-push"],
        ] {
            assert!(read(args), "{args:?} reads");
        }
        for args in [
            &["commit", "-m", "fix"][..],
            &["-c", "core.editor=true", "rebase", "-i", "main"],
            &["config", "user.name", "poorgit"],
            &["stash", "push", "-m", "wip"],
            &["remote", "add", "origin", "url"],
            &["symbolic-ref", "HEAD", "refs/heads/main"],
            &["branch", "-d", "topic"],
            &["apply", "--cached", "-"],
            &["read-tree", "-m", "-u", "HEAD", "tree"],
        ] {
            assert!(!read(args), "{args:?} changes something");
        }
    }

    #[test]
    fn streams_output_a_line_at_a_time() {
        let mut output = Output::new(&["push"], true);
        assert_eq!(output.completed_lines(b"pre-push: lint"), None);
        assert_eq!(
            output.completed_lines(b"ing\nWriting objects:  50%\rWriting objects: 1"),
            Some("pre-push: linting\nWriting objects:  50%\r".into())
        );
        let split = "é".as_bytes();
        assert_eq!(output.completed_lines(&split[..1]), None);
        assert_eq!(
            output.completed_lines(&[&split[1..], b"\n"].concat()),
            Some("Writing objects: 1é\n".into()),
            "a character split between reads comes whole"
        );
        assert_eq!(
            output.completed_lines(b"\x1b[33mhint: diverged\x1b[m\x1b[K\n"),
            Some("hint: diverged\n".into())
        );
    }

    #[test]
    fn leaves_out_colours_and_links() {
        let printed = "\x1b[1;31mred\x1b[0m \x1b]8;;https://example.com\x1b\\link\x1b]8;;\x07 [33m";
        assert_eq!(plain(printed), "red link [33m");
    }

    #[test]
    fn streams_nothing_of_what_isnt_logged() {
        assert_eq!(Output::new(&["push"], false).completed_lines(b"a\n"), None);
        assert_eq!(
            Output::new(&["ls-remote", "origin"], true).completed_lines(b"a\n"),
            None,
            "it only reads"
        );
    }
}

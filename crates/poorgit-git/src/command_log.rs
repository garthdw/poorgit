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

/// Logs git run with `args`.
pub(crate) fn command(args: &[impl AsRef<OsStr>]) {
    send(Logged::Command(format!("git {}", display_args(args))));
}

/// What a command prints, logged as it prints it, a line at a time so that what is masked
/// (`masked`) isn't split, and nor is a character.
pub(crate) struct Output {
    logged: bool,
    pending: Vec<u8>,
}

impl Output {
    pub(crate) fn new(logged: bool) -> Self {
        Self {
            logged,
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn streams_output_a_line_at_a_time() {
        let mut output = Output::new(true);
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
        assert_eq!(Output::new(false).completed_lines(b"a\n"), None);
    }
}

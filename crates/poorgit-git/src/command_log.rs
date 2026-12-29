//! The git commands poorgit runs that change something, for its command log, as lazygit's
//! `LogCommand` shows them, and what those that take a while print as they run, as lazygit's
//! `cmdWriter` streams it. Reads aren't logged, as lazygit runs its reads `DontLog`: they say
//! nothing about what poorgit did, and a refresh would bury the rest under them.

use std::ffi::OsStr;
use std::fmt;
use std::sync::{Arc, LazyLock};

use regex::Regex;

use crate::command::display_args;

/// What goes in the command log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Logged {
    /// A git command, as a shell would show it.
    Command(String),
    /// More of what the command logged last has printed, carriage returns and all.
    Output(String),
}

/// Where logged commands and their output go, if anywhere.
#[derive(Clone, Default)]
pub struct CommandLog(Option<Arc<dyn Fn(Logged) + Send + Sync>>);

impl CommandLog {
    pub fn new(sink: impl Fn(Logged) + Send + Sync + 'static) -> Self {
        Self(Some(Arc::new(sink)))
    }

    pub fn log(&self, logged: Logged) {
        if let Some(sink) = &self.0 {
            sink(logged);
        }
    }

    /// Logs git run with `args`.
    pub(crate) fn command(&self, args: &[impl AsRef<OsStr>]) {
        self.log(Logged::Command(format!("git {}", display_args(args))));
    }
}

impl fmt::Debug for CommandLog {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.debug_tuple("CommandLog")
            .field(&self.0.is_some())
            .finish()
    }
}

/// Two are the same if they log to the same place.
impl PartialEq for CommandLog {
    fn eq(&self, other: &Self) -> bool {
        match (&self.0, &other.0) {
            (Some(sink), Some(other)) => Arc::ptr_eq(sink, other),
            (None, None) => true,
            _ => false,
        }
    }
}

impl Eq for CommandLog {}

/// What a command prints, logged as it prints it, a line at a time so that what is masked
/// (`masked`) isn't split, and nor is a character.
pub(crate) struct Output {
    log: CommandLog,
    pending: Vec<u8>,
}

impl Output {
    pub(crate) fn new(log: CommandLog) -> Self {
        Self {
            log,
            pending: Vec::new(),
        }
    }

    /// Logs the lines `chunk` completes, with `secrets` masked.
    pub(crate) fn write(&mut self, chunk: &[u8], secrets: &[String]) {
        if let Some(lines) = self.completed_lines(chunk) {
            self.log.log(Logged::Output(masked(&lines, secrets)));
        }
    }

    fn completed_lines(&mut self, chunk: &[u8]) -> Option<String> {
        self.log.0.as_ref()?;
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
        if !self.pending.is_empty() {
            let rest = std::mem::take(&mut self.pending);
            self.log.log(Logged::Output(masked(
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
    use std::sync::Mutex;

    use anyhow::{Context as _, Result};

    use super::*;
    use crate::MergeVariant;
    use crate::test_support::{git, isolate, open_repo};

    #[test]
    fn logs_what_changes_something_and_not_what_only_reads() -> Result<()> {
        isolate();
        let logged = Arc::new(Mutex::new(Vec::new()));
        let log = CommandLog::new({
            let logged = logged.clone();
            move |entry| {
                if let Logged::Command(command) = entry {
                    logged.lock().expect("no test panicked").push(command);
                }
            }
        });
        let take = || std::mem::take(&mut *logged.lock().expect("no test panicked"));

        let dir = tempfile::tempdir()?;
        let commit = |name: &str| -> Result<()> {
            std::fs::write(dir.path().join(name), name)?;
            git(dir.path(), &["add", "."])?;
            git(dir.path(), &["commit", "-q", "-m", name])?;
            Ok(())
        };
        git(dir.path(), &["init", "-q", "-b", "main"])?;
        commit("base")?;
        git(dir.path(), &["checkout", "-q", "-b", "topic"])?;
        commit("theirs")?;
        git(dir.path(), &["checkout", "-q", "main"])?;
        commit("ours")?;
        let repo = open_repo(dir.path())?.logging_to(log);

        repo.merge().losses("topic")?;
        assert_eq!(take(), [""; 0], "what a merge would lose");
        repo.merge()
            .command("topic", MergeVariant::Regular, "")?
            .run()?;
        let merged = take();
        assert_eq!(merged.len(), 1, "{merged:?}");

        std::fs::write(dir.path().join("base"), "changed")?;
        let base = repo
            .working_tree()
            .status(50)?
            .pop()
            .context("nothing changed")?;
        repo.working_tree()
            .stage_files(std::slice::from_ref(&base))?;
        assert_eq!(take(), ["git add --update -- base"]);
        Ok(())
    }

    #[test]
    fn streams_output_a_line_at_a_time() {
        let mut output = Output::new(CommandLog::new(|_| {}));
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
        assert_eq!(
            Output::new(CommandLog::default()).completed_lines(b"a\n"),
            None
        );
    }
}

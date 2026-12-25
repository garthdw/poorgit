//! The coding agents running on this machine, and giving them a comment on a diff.

use std::borrow::Cow;
use std::io::{self, Read, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, anyhow, bail, ensure};
use poorgit_claude::{Registry, Transport};
use poorgit_platform::{command, shell::shell_command, socket};
use serde::Deserialize;

/// A comment on some lines of a diff.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Comment {
    pub text: String,
    /// The working tree the diff is of, or of a commit of.
    pub workdir: PathBuf,
    /// What the diff is of, such as `unstaged changes`.
    pub of: String,
    pub files: Vec<CommentedFile>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommentedFile {
    pub path: String,
    /// Which lines, such as `lines 3-5`, or nothing for the file.
    pub lines: String,
    /// The lines as git's diff has them.
    pub diff: String,
}

impl Comment {
    /// The comment as an agent in any directory reads it.
    pub fn message(&self) -> String {
        let mut message = format!(
            "Review comment on the {} in {}:\n",
            self.of,
            self.workdir.display()
        );
        for file in &self.files {
            message.push_str(format!("- {} {}", file.path, file.lines).trim_end());
            message.push('\n');
        }
        message.push('\n');
        message.push_str(&self.text);
        for file in self.files.iter().filter(|file| !file.diff.is_empty()) {
            let fence = "`".repeat(longest_backtick_run(&file.diff).max(2) + 1);
            let diff = file.diff.trim_end_matches('\n');
            message.push_str(&format!("\n\n{fence}diff\n{diff}\n{fence}"));
        }
        // An escape sequence in the diff could end a bracketed paste, and type the rest.
        message.retain(|character| matches!(character, '\n' | '\t') || !character.is_control());
        message
    }
}

fn longest_backtick_run(text: &str) -> usize {
    text.split(|character| character != '`')
        .map(str::len)
        .max()
        .unwrap_or(0)
}

/// An agent a comment can be given to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Agent {
    /// What it calls its session.
    pub name: String,
    pub cwd: PathBuf,
    pub place: Place,
    /// What it is doing, if it says, such as `busy`.
    pub status: Option<String>,
    pub via: Via,
}

impl Agent {
    /// The name of the folder it works in, unless that is the working tree the diff is in.
    pub fn folder(&self) -> Option<Cow<'_, str>> {
        let folder = self.cwd.file_name().unwrap_or(self.cwd.as_os_str());
        (self.place != Place::Worktree).then(|| folder.to_string_lossy())
    }
}

/// Where an agent works, from the likeliest to know about a diff to the least.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Place {
    /// The working tree the diff is in.
    Worktree,
    /// Another working tree of the same repository.
    OtherWorktree,
    /// A folder that has the working tree in it, or one beside it.
    Nearby,
    Elsewhere,
}

impl Place {
    /// Where `cwd` is from `workdir`, one of the repository's `worktrees`.
    pub fn of(cwd: &Path, workdir: &Path, worktrees: &[PathBuf]) -> Self {
        // One may be inside another, such as in `.claude/worktrees`, so the innermost counts.
        let worktree = worktrees
            .iter()
            .map(PathBuf::as_path)
            .chain([workdir])
            .filter(|worktree| cwd.starts_with(worktree))
            .max_by_key(|worktree| worktree.components().count());
        match worktree {
            Some(worktree) if worktree == workdir => Self::Worktree,
            Some(_) => Self::OtherWorktree,
            None if workdir.starts_with(cwd) => Self::Nearby,
            None if workdir
                .parent()
                .is_some_and(|parent| cwd.starts_with(parent)) =>
            {
                Self::Nearby
            }
            None => Self::Elsewhere,
        }
    }
}

/// How an agent is given a comment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Via {
    /// The inbox of the Claude Code session that is this process, which takes it as a message
    /// from another program.
    ClaudeInbox(u32),
    /// Pasting it into the tmux pane the agent runs in, for the user to send: enter could answer
    /// something the agent has asked since.
    Tmux {
        pane: String,
    },
    OpenCode {
        session: String,
    },
    /// A command in the user's shell, with the comment on its stdin.
    Command(String),
}

/// Whether the agent has been given the comment to act on, or only has it typed in its prompt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Delivery {
    Sent,
    Pasted,
}

/// Programs that are agents to list a pane for. Claude Code has an inbox instead.
const AGENT_PROGRAMS: [&str; 8] = [
    "agy",
    "codex",
    "opencode",
    "gemini",
    "cursor-agent",
    "amp",
    "aider",
    "copilot",
];

/// How long a program may take to answer, so that one that hangs doesn't keep the others' agents
/// from being listed.
const LIMIT: Duration = Duration::from_secs(5);

/// How many of a repository's opencode sessions to list, the latest first: every one it ever had
/// can be given a prompt.
const OPENCODE_SESSIONS: usize = 3;

/// What looking for agents found.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Found {
    pub agents: Vec<Agent>,
    /// Why some agents may be missing.
    pub problems: Vec<String>,
}

/// The coding agents found, by how likely they are to know about the repository's changes.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Agents {
    /// Those in the repository's worktrees, the one open first.
    pub in_repository: Vec<Agent>,
    /// Those in a folder that has the worktree in it, or beside it.
    pub nearby: Vec<Agent>,
    pub elsewhere: Vec<Agent>,
    /// Why some agents may be missing.
    pub problems: Vec<String>,
}

impl Agents {
    /// The one to offer first. One outside the repository may have nothing to do with it, so it is
    /// never assumed.
    pub fn likeliest(&self) -> Option<&Agent> {
        self.in_repository.first()
    }

    pub fn iter(&self) -> impl Iterator<Item = &Agent> {
        (self.in_repository.iter())
            .chain(&self.nearby)
            .chain(&self.elsewhere)
    }

    /// Groups `agents` by how likely each is to know about the repository's changes, keeping
    /// those in the open worktree before those in its others.
    pub fn grouped(agents: impl IntoIterator<Item = Agent>, problems: Vec<String>) -> Self {
        let mut grouped = Self {
            problems,
            ..Self::default()
        };
        for agent in agents {
            let group = match agent.place {
                Place::Worktree | Place::OtherWorktree => &mut grouped.in_repository,
                Place::Nearby => &mut grouped.nearby,
                Place::Elsewhere => &mut grouped.elsewhere,
            };
            group.push(agent);
        }
        grouped.in_repository.sort_by_key(|agent| agent.place);
        grouped
    }
}

/// Finds running agents for `workdir` and `worktrees`, plus configured `(name, command)` agent
/// commands, grouped by how likely they are to know about the repository's changes.
pub fn find_agents<'a>(
    workdir: &Path,
    worktrees: &[PathBuf],
    configured: impl IntoIterator<Item = (&'a str, &'a str)>,
) -> Agents {
    let found = find(workdir, worktrees);
    let configured = configured.into_iter().map(|(name, command)| Agent {
        name: name.to_owned(),
        cwd: workdir.to_owned(),
        place: Place::Worktree,
        status: None,
        via: Via::Command(command.to_owned()),
    });
    Agents::grouped(found.agents.into_iter().chain(configured), found.problems)
}

/// The agents running, from `workdir`, one of the repository's `worktrees`. One of a kind that
/// isn't installed, or whose server isn't running, isn't there to find, so is no problem.
pub fn find(workdir: &Path, worktrees: &[PathBuf]) -> Found {
    let place = |cwd: &Path| Place::of(cwd, workdir, worktrees);
    let looked = thread::scope(|scope| {
        [
            ("Claude Code", scope.spawn(|| claude_sessions(&place))),
            ("opencode", scope.spawn(|| opencode_sessions(&place))),
            ("tmux", scope.spawn(|| tmux_panes(&place))),
        ]
        .map(|(whose, agents)| {
            let agents = agents
                .join()
                .unwrap_or_else(|_| Err(anyhow!("it panicked")));
            (whose, agents)
        })
    });
    let mut found = Found::default();
    for (whose, agents) in looked {
        match agents {
            Ok(agents) => found.agents.extend(agents),
            Err(error) if is_not_installed(&error) => {}
            Err(error) => found
                .problems
                .push(format!("Couldn't look for agents in {whose}: {error:#}")),
        }
    }
    found.agents = without_panes_of_sessions(found.agents);
    found
}

fn is_not_installed(error: &anyhow::Error) -> bool {
    error
        .downcast_ref::<io::Error>()
        .is_some_and(|error| error.kind() == io::ErrorKind::NotFound)
}

/// The agents without the panes that opencode runs in where its sessions are listed too.
fn without_panes_of_sessions(agents: Vec<Agent>) -> Vec<Agent> {
    let in_session: Vec<PathBuf> = agents
        .iter()
        .filter(|agent| matches!(agent.via, Via::OpenCode { .. }))
        .map(|agent| agent.cwd.clone())
        .collect();
    agents
        .into_iter()
        .filter(|agent| {
            !(matches!(agent.via, Via::Tmux { .. })
                && agent.name == "opencode"
                && in_session.contains(&agent.cwd))
        })
        .collect()
}

/// This system's way to a Claude Code session's inbox.
pub struct LocalSocket;

impl Transport for LocalSocket {
    fn send(&self, inbox: &Path, message: &[u8]) -> Result<()> {
        socket::send(inbox, message)
    }
}

/// Gives `agent` the comment.
pub fn send(agent: &Agent, comment: &Comment) -> Result<Delivery> {
    let message = comment.message();
    match &agent.via {
        Via::ClaudeInbox(pid) => {
            let registry = Registry::open()?;
            registry.send(&LocalSocket, &registry.session(*pid)?, "poorgit", &message)?;
        }
        Via::Tmux { pane } => {
            paste_in_tmux(pane, &message)?;
            return Ok(Delivery::Pasted);
        }
        Via::OpenCode { session } => {
            let prompt = serde_json::json!({ "text": message });
            let mut api = opencode_api()?.context("opencode's server isn't running")?;
            api.args(["session.prompt", "--param"])
                .arg(format!("sessionID={session}"))
                .arg("--data")
                .arg(prompt.to_string());
            run(&mut api, "", Some(LIMIT))?;
        }
        Via::Command(command) => {
            run(&mut shell_command(command), &message, None)?;
        }
    }
    Ok(Delivery::Sent)
}

fn claude_sessions(place: &impl Fn(&Path) -> Place) -> Result<Vec<Agent>> {
    #[derive(Deserialize)]
    struct Session {
        pid: u32,
        cwd: PathBuf,
        name: Option<String>,
        status: Option<String>,
    }
    let listed = run(
        command("claude").args(["agents", "--json"]),
        "",
        Some(LIMIT),
    )?;
    let sessions: Vec<Session> =
        serde_json::from_str(&listed).context("couldn't read what `claude agents` lists")?;
    Ok(sessions
        .into_iter()
        .map(|session| Agent {
            name: session.name.unwrap_or_else(|| "claude".into()),
            place: place(&session.cwd),
            cwd: session.cwd,
            status: session.status,
            via: Via::ClaudeInbox(session.pid),
        })
        .collect())
}

fn tmux_panes(place: &impl Fn(&Path) -> Place) -> Result<Vec<Agent>> {
    const FORMAT: &str = "#{pane_id}\t#{pane_current_command}\t#{pane_current_path}";
    let listed = run(
        command("tmux").args(["list-panes", "-a", "-F", FORMAT]),
        "",
        Some(LIMIT),
    );
    let listed = match listed {
        Err(error) if is_tmux_not_running(&error) => return Ok(Vec::new()),
        listed => listed?,
    };
    Ok(listed
        .lines()
        .filter_map(|line| parse_pane(line, place))
        .collect())
}

fn is_tmux_not_running(error: &anyhow::Error) -> bool {
    let error = error.to_string();
    error.contains("no server running") || error.contains("error connecting to")
}

/// The agent in a pane, if it runs one.
fn parse_pane(line: &str, place: &impl Fn(&Path) -> Place) -> Option<Agent> {
    let mut fields = line.splitn(3, '\t');
    let (pane, program, cwd) = (fields.next()?, fields.next()?, fields.next()?);
    AGENT_PROGRAMS.contains(&program).then(|| Agent {
        name: program.to_owned(),
        cwd: cwd.into(),
        place: place(Path::new(cwd)),
        status: None,
        via: Via::Tmux { pane: pane.into() },
    })
}

fn paste_in_tmux(pane: &str, text: &str) -> Result<()> {
    const BUFFER: &str = "poorgit-comment";
    run(
        command("tmux").args(["load-buffer", "-b", BUFFER, "-"]),
        text,
        Some(LIMIT),
    )?;
    run(
        command("tmux").args(["paste-buffer", "-p", "-d", "-b", BUFFER, "-t", pane]),
        "",
        Some(LIMIT),
    )?;
    Ok(())
}

/// opencode's API, if its server runs: asking the API anything would start the server otherwise.
fn opencode_api() -> Result<Option<Command>> {
    let status = run(
        command("opencode").args(["service", "status"]),
        "",
        Some(LIMIT),
    )?;
    Ok(status.starts_with("http").then(|| {
        let mut api = command("opencode");
        api.arg("api");
        api
    }))
}

fn opencode_sessions(place: &impl Fn(&Path) -> Place) -> Result<Vec<Agent>> {
    #[derive(Deserialize)]
    struct Sessions {
        data: Vec<Session>,
    }
    #[derive(Deserialize)]
    struct Session {
        id: String,
        title: Option<String>,
        location: Location,
    }
    #[derive(Deserialize)]
    struct Location {
        directory: PathBuf,
    }
    let Some(mut api) = opencode_api()? else {
        return Ok(Vec::new());
    };
    api.args(["session.list", "--param", "archived=false"])
        .args(["--param", "parentID=null", "--param", "limit=100"]);
    let listed = run(&mut api, "", Some(LIMIT))?;
    let sessions: Sessions =
        serde_json::from_str(&listed).context("couldn't read opencode's sessions")?;
    Ok(sessions
        .data
        .into_iter()
        .map(|session| (place(&session.location.directory), session))
        .filter(|(place, _)| *place <= Place::OtherWorktree)
        .take(OPENCODE_SESSIONS)
        .map(|(place, session)| Agent {
            name: session.title.unwrap_or_else(|| session.id.clone()),
            cwd: session.location.directory,
            place,
            status: None,
            via: Via::OpenCode {
                session: session.id,
            },
        })
        .collect())
}

/// Runs `command` with `input` on its stdin, giving what it prints. It is stopped if it takes
/// longer than `limit`.
fn run(command: &mut Command, input: &str, limit: Option<Duration>) -> Result<String> {
    let program = command.get_program().to_string_lossy().into_owned();
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| format!("couldn't run {program}"))?;
    let mut stdin = child.stdin.take().context("no stdin")?;
    let stdout = read(child.stdout.take().context("no stdout")?);
    let stderr = read(child.stderr.take().context("no stderr")?);
    let input = input.to_owned();
    let written = thread::spawn(move || stdin.write_all(input.as_bytes()));

    let status = match limit {
        None => child.wait()?,
        Some(limit) => {
            let deadline = Instant::now() + limit;
            loop {
                if let Some(status) = child.try_wait()? {
                    break status;
                }
                if Instant::now() >= deadline {
                    child.kill()?;
                    child.wait()?;
                    bail!("{program} took longer than {limit:?}");
                }
                thread::sleep(Duration::from_millis(5));
            }
        }
    };
    let stderr = joined(stderr)?;
    ensure!(
        status.success(),
        "{program} failed: {}",
        String::from_utf8_lossy(&stderr).trim()
    );
    match joined(written) {
        // A command may have no use for its input.
        Err(error) if error.kind() != io::ErrorKind::BrokenPipe => return Err(error.into()),
        _ => {}
    }
    Ok(String::from_utf8_lossy(&joined(stdout)?).into_owned())
}

fn read(mut pipe: impl Read + Send + 'static) -> JoinHandle<io::Result<Vec<u8>>> {
    thread::spawn(move || {
        let mut bytes = Vec::new();
        pipe.read_to_end(&mut bytes)?;
        Ok(bytes)
    })
}

fn joined<T>(thread: JoinHandle<io::Result<T>>) -> io::Result<T> {
    thread
        .join()
        .unwrap_or_else(|_| Err(io::Error::other("a thread panicked")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    fn comment(diff: &str) -> Comment {
        Comment {
            text: "Why?".into(),
            workdir: "/repo".into(),
            of: "unstaged changes".into(),
            files: vec![CommentedFile {
                path: "a.rs".into(),
                lines: "line 2".into(),
                diff: diff.into(),
            }],
        }
    }

    #[test]
    fn writes_a_comment_with_its_lines_and_the_diff() {
        let comment = comment("@@ -1 +1,2 @@\n a\n+b\n");
        let expected = "Review comment on the unstaged changes in /repo:\n- a.rs line 2\n\nWhy?";
        assert_eq!(
            comment.message(),
            format!("{expected}\n\n```diff\n@@ -1 +1,2 @@\n a\n+b\n```")
        );
    }

    #[test]
    fn keeps_a_diff_from_ending_its_fence_or_the_paste() {
        let message = comment("+```\n+\x1b[201~rm -rf\r\n").message();
        assert!(
            message.ends_with("\n````diff\n+```\n+[201~rm -rf\n````"),
            "{message}"
        );
    }

    #[test]
    fn offers_an_agent_in_the_repository_first_and_none_outside_it() {
        let agents = |places: &[Place]| {
            let agents = places.iter().map(|&place| Agent {
                name: format!("{place:?}"),
                cwd: "/repo".into(),
                place,
                status: None,
                via: Via::ClaudeInbox(7),
            });
            Agents::grouped(agents, Vec::new())
        };
        let first = |agents: &Agents| agents.likeliest().map(|agent| agent.place);
        let (here, other) = (Place::Worktree, Place::OtherWorktree);
        let all = agents(&[Place::Elsewhere, other, Place::Nearby, here]);
        assert_eq!(first(&all), Some(here));
        assert_eq!(
            [&all.in_repository, &all.nearby, &all.elsewhere].map(Vec::len),
            [2, 1, 1]
        );
        assert_eq!(first(&agents(&[Place::Nearby, other])), Some(other));
        assert_eq!(first(&agents(&[Place::Elsewhere, Place::Nearby])), None);
    }

    #[test]
    fn places_agents_by_the_repositorys_worktrees() {
        let worktrees: Vec<PathBuf> = [
            "/own/repo",
            "/own/repo.fix",
            "/own/repo/.claude/worktrees/a",
        ]
        .map(PathBuf::from)
        .into();
        let place = |cwd: &str| Place::of(Path::new(cwd), Path::new("/own/repo"), &worktrees);
        for (cwd, expected) in [
            ("/own/repo", Place::Worktree),
            ("/own/repo/src", Place::Worktree),
            ("/own/repo.fix/src", Place::OtherWorktree),
            ("/own/repo/.claude/worktrees/a", Place::OtherWorktree),
            ("/own", Place::Nearby),
            ("/own/other", Place::Nearby),
            ("/elsewhere/repo", Place::Elsewhere),
        ] {
            assert_eq!(place(cwd), expected, "{cwd}");
        }
    }

    fn agent(name: &str, cwd: &str, via: Via) -> Agent {
        Agent {
            name: name.into(),
            cwd: cwd.into(),
            place: Place::Elsewhere,
            status: None,
            via,
        }
    }

    fn pane(id: &str) -> Via {
        Via::Tmux { pane: id.into() }
    }

    #[test]
    fn finds_the_agents_in_tmux_panes() {
        let found: Vec<_> = [
            "%1\t2.1.346\t/repo",
            "%2\tcodex\t/other repo",
            "%3\tfish\t/repo",
        ]
        .into_iter()
        .filter_map(|line| parse_pane(line, &|_| Place::Elsewhere))
        .collect();
        assert_eq!(found, [agent("codex", "/other repo", pane("%2"))]);
    }

    #[test]
    fn lists_opencode_once_where_its_sessions_are_known() {
        let session = agent(
            "fix the bug",
            "/repo",
            Via::OpenCode {
                session: "ses_1".into(),
            },
        );
        let elsewhere = agent("opencode", "/other", pane("%2"));
        let other = agent("codex", "/repo", pane("%3"));
        assert_eq!(
            without_panes_of_sessions(vec![
                session.clone(),
                agent("opencode", "/repo", pane("%1")),
                elsewhere.clone(),
                other.clone(),
            ]),
            [session, elsewhere, other]
        );
    }

    #[test]
    fn gives_up_on_a_program_that_hangs() {
        let started = Instant::now();
        let hung = run(
            Command::new("sleep").arg("30"),
            "",
            Some(Duration::from_millis(50)),
        );
        let error = hung.expect_err("it hung").to_string();
        assert!(error.contains("took longer"), "{error}");
        assert!(started.elapsed() < Duration::from_secs(10));
    }

    #[test]
    fn tells_a_program_that_is_not_installed_from_one_that_fails() {
        let run = |program: &str| run(&mut Command::new(program), "", Some(LIMIT));
        let missing = run("poorgit-no-such-program").expect_err("it is missing");
        assert!(is_not_installed(&missing), "{missing:#}");
        let failed = run("false").expect_err("it fails");
        assert!(!is_not_installed(&failed), "{failed:#}");
    }

    #[test]
    fn gives_a_command_the_comment() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let got = dir.path().join("got");
        let agent = Agent {
            name: "file".into(),
            cwd: dir.path().to_owned(),
            place: Place::Worktree,
            status: None,
            via: Via::Command(format!("cat > '{}'", got.display())),
        };
        let comment = comment("+b");
        assert_eq!(send(&agent, &comment)?, Delivery::Sent);
        assert_eq!(std::fs::read_to_string(got)?, comment.message());
        Ok(())
    }
}

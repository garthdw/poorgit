//! The pull requests of a repository's branches on GitHub, fetched through `gh`, as lazygit's
//! `GitHubCommands` fetches them.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::LazyLock;
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, anyhow, bail, ensure};
use regex::Regex;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use sha2::{Digest, Sha256};

use crate::forge::{BaseSetting, Forge};
use crate::pull_request::{
    BuildsOn, Checks, DiffLine, MergeOffer, PullRequest, ReviewRequest, Reviewable, State, Threads,
    ViewedState,
};
use crate::{HostedRepo, Provider};

mod review;

/// GitHub's CLI, which holds the user's logins, and talks to GitHub with them.
pub struct Gh {
    program: OsString,
    /// How long a request may take: the pull requests aren't worth waiting minutes for on a dead
    /// network, and the next fetch tries again.
    timeout: Duration,
}

impl Gh {
    /// The `gh` that `$GH_PATH` names, as gh's own extensions find it, else the one on `PATH`.
    pub fn from_env() -> Self {
        let program = std::env::var_os("GH_PATH").filter(|path| !path.is_empty());
        Self {
            program: program.unwrap_or_else(|| "gh".into()),
            timeout: Duration::from_secs(10),
        }
    }

    /// Whether gh is installed and logged in to `host`. Neither is an error: without them there
    /// are just no pull requests to show. A gh that fails for another reason is.
    ///
    /// It may take as long as it likes, as gh can be refreshing the token, and one killed as it
    /// does may leave the user logged out.
    fn is_logged_in(&self, host: &str) -> Result<bool> {
        let output = poorgit_platform::command(&self.program)
            .args(["auth", "token", "--hostname", host])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .output();
        let output = match output {
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(false),
            output => output.with_context(|| format!("couldn't run {:?}", self.program))?,
        };
        if output.status.success() {
            return Ok(true);
        }
        let error = String::from_utf8_lossy(&output.stderr);
        ensure!(
            error.contains("no oauth token"),
            "gh couldn't say whether it is logged in to {host} ({}): {}",
            output.status,
            error.trim()
        );
        Ok(false)
    }

    /// lazygit's `FetchRecentPRs`: the newest few pull requests from each of `branches`, by
    /// their names on the remotes they are on, into `repo`. Up to five requests go at a time,
    /// each for at least ten branches.
    fn pull_requests(&self, repo: &HostedRepo, branches: &[String]) -> Result<Vec<PullRequest>> {
        if branches.is_empty() {
            return Ok(Vec::new());
        }
        let per_request = (branches.len() / 5).max(10);
        std::thread::scope(|scope| {
            let requests: Vec<_> = branches
                .chunks(per_request)
                .map(|chunk| scope.spawn(move || self.request(repo, chunk)))
                .collect();
            let mut pull_requests = Vec::new();
            for request in requests {
                let fetched = request
                    .join()
                    .map_err(|_| anyhow!("fetching pull requests panicked"))??;
                pull_requests.extend(fetched);
            }
            Ok(pull_requests)
        })
    }

    fn request(&self, repo: &HostedRepo, branches: &[String]) -> Result<Vec<PullRequest>> {
        let names: Vec<String> = (1..=branches.len())
            .map(|index| format!("branch{index}"))
            .collect();
        let variables: Vec<(&str, &str)> = [("owner", &repo.owner), ("repo", &repo.name)]
            .into_iter()
            .chain(
                names
                    .iter()
                    .zip(branches)
                    .map(|(name, branch)| (name.as_str(), branch)),
            )
            .map(|(name, value)| (name, value.as_str()))
            .collect();
        let found = self.graphql(&repo.web_domain, &query(branches.len()), &variables)?;
        Ok(pull_requests_in(found))
    }

    /// What GitHub's GraphQL API on `host` answers `query` with, given its string `variables`.
    pub(crate) fn graphql<T: DeserializeOwned>(
        &self,
        host: &str,
        query: &str,
        variables: &[(&str, &str)],
    ) -> Result<T, RequestError> {
        let mut command = poorgit_platform::command(&self.program);
        command
            .args(["api", "graphql", "--hostname", host])
            .arg("-f")
            .arg(format!("query={query}"));
        for (name, value) in variables {
            command.arg("-f").arg(format!("{name}={value}"));
        }
        Ok(parse_response(&output_within(
            command,
            Stdio::piped(),
            self.timeout,
        )?)?)
    }

    /// The answer of GitHub's REST API at `path`, asked with gh's `arguments`.
    fn rest<T: DeserializeOwned>(
        &self,
        host: &str,
        path: &str,
        arguments: &[&str],
    ) -> Result<T, RequestError> {
        let mut command = poorgit_platform::command(&self.program);
        command
            .args(["api", path, "--hostname", host])
            .args(arguments);
        Ok(
            serde_json::from_slice(&output_within(command, Stdio::piped(), self.timeout)?)
                .context("reading GitHub's response")?,
        )
    }

    fn image(&self, repo: &HostedRepo, url: &str) -> Result<Vec<u8>> {
        static SOURCE: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(r#"<img src="(https://[^"]+)""#).expect("the pattern is valid")
        });
        let source = self
            .source(repo, url, &format!("![](<{url}>)"), &SOURCE)?
            .with_context(|| format!("GitHub shows no image for {url}"))?;
        Ok(output_within(
            self.download(repo, &source),
            Stdio::piped(),
            self.timeout,
        )?)
    }

    fn video(&self, repo: &HostedRepo, url: &str, directory: &Path) -> Result<PathBuf> {
        static SOURCE: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(r#"<video src="(https://[^"]+)""#).expect("the pattern is valid")
        });
        /// GitHub takes videos of up to 100 MB.
        const TIMEOUT: Duration = Duration::from_secs(5 * 60);
        let source = self
            .source(repo, url, url, &SOURCE)?
            .with_context(|| format!("GitHub shows no video for {url}"))?;
        let path = source.split(['?', '#']).next().unwrap_or_default();
        // The file is opened in the program for its extension, so no other may get through.
        let suffix = [".mp4", ".mov", ".webm"]
            .into_iter()
            .find(|suffix| path.to_ascii_lowercase().ends_with(suffix))
            .with_context(|| format!("{url} isn't a kind of video that GitHub shows"))?;
        let file = tempfile::Builder::new()
            .prefix("video-")
            .suffix(suffix)
            .tempfile_in(directory)?;
        output_within(self.download(repo, &source), file.reopen()?.into(), TIMEOUT)
            // Anyone with the address can load the video until it expires.
            .map_err(|error| anyhow!(error.to_string().replace(&source, url)))?;
        Ok(file.into_temp_path().keep()?)
    }

    /// Where GitHub's pages load what is at `url` from, which `pattern` finds in how GitHub renders
    /// `markdown`: a file attached to a private repository is only at an address made for whoever
    /// asks, and any other site's comes through GitHub, so that the site doesn't learn who reads
    /// the text.
    fn source(
        &self,
        repo: &HostedRepo,
        url: &str,
        markdown: &str,
        pattern: &Regex,
    ) -> Result<Option<String>> {
        ensure!(
            (url.starts_with("https://") || url.starts_with("http://"))
                && !url.contains(['<', '>', '\\', ')'])
                && !url.chars().any(char::is_control),
            "{url} isn't the address of an image or video"
        );
        let host = &repo.web_domain;
        let mut command = poorgit_platform::command(&self.program);
        command
            .args(["api", "markdown", "--hostname", host, "-f", "mode=gfm"])
            .arg("-f")
            .arg(format!("context={}/{}", repo.owner, repo.name))
            .arg("-f")
            .arg(format!("text={markdown}"));
        let html = String::from_utf8(output_within(command, Stdio::piped(), self.timeout)?)?;
        let Some(found) = pattern.captures(&html) else {
            return Ok(None);
        };
        let (_, [source]) = found.extract();
        ensure!(
            is_served_by_github(source, host),
            "{url} isn't served by GitHub"
        );
        Ok(Some(source.replace("&amp;", "&")))
    }

    /// Prints the file at `source`, which `Gh::source` found.
    fn download(&self, repo: &HostedRepo, source: &str) -> Command {
        let mut command = poorgit_platform::command(&self.program);
        command.args(["api", "--hostname", &repo.web_domain, source]);
        command
    }
}

fn is_served_by_github(source: &str, host: &str) -> bool {
    if source.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return false;
    }
    let Some(rest) = source.strip_prefix("https://") else {
        return false;
    };
    let Some(authority) = rest.split(['/', '?', '#']).next() else {
        return false;
    };
    if authority.is_empty() || authority.contains(['@', '\\', '&']) {
        return false;
    }
    crate::host_matches(authority, host) || crate::host_matches(authority, "githubusercontent.com")
}

/// What to ask of a pull request for a `Node`.
pub(crate) const NODE_FIELDS: &str = "title headRefName state number url isDraft \
     headRef { target { ... on Commit { statusCheckRollup { state } } } } \
     headRepositoryOwner { login }";

/// lazygit's `fetchPullRequestsQuery`, a field `a1`, `a2` and so on for each branch, given as
/// `$branch1`, `$branch2` and so on. A branch may have several, from different forks, which
/// `by_branch` tells apart.
fn query(branches: usize) -> String {
    let declarations: String = (1..=branches)
        .map(|index| format!(", $branch{index}: String!"))
        .collect();
    let fields: String = (1..=branches)
        .map(|index| {
            format!(
                "    a{index}: pullRequests(first: 5, headRefName: $branch{index}, \
                 orderBy: {{field: CREATED_AT, direction: DESC}}) {{ ...pullRequests }}\n"
            )
        })
        .collect();
    format!(
        "query($owner: String!, $repo: String!{declarations}) {{
  repository(owner: $owner, name: $repo) {{
{fields}  }}
}}
fragment pullRequests on PullRequestConnection {{
  edges {{ node {{ {NODE_FIELDS} }} }}
}}
"
    )
}

#[derive(Deserialize)]
struct Response<T> {
    data: T,
}

#[derive(Deserialize)]
struct Found {
    repository: BTreeMap<String, Connection>,
}

#[derive(Deserialize)]
struct Connection {
    edges: Vec<Edge>,
}

#[derive(Deserialize)]
struct Edge {
    node: Node,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Node {
    title: String,
    head_ref_name: String,
    state: ApiState,
    number: u64,
    url: String,
    is_draft: bool,
    /// Gone once the branch is deleted.
    head_ref: Option<HeadRef>,
    /// Gone with a deleted fork.
    head_repository_owner: Option<Login>,
}

#[derive(Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
enum ApiState {
    Open,
    Closed,
    Merged,
}

#[derive(Deserialize)]
struct HeadRef {
    target: Option<Target>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Target {
    #[serde(default)]
    status_check_rollup: Option<Rollup>,
}

#[derive(Deserialize)]
struct Rollup {
    state: Checks,
}

#[derive(Deserialize)]
pub(crate) struct Login {
    pub(crate) login: String,
}

fn parse_response<T: DeserializeOwned>(response: &[u8]) -> Result<T> {
    let response: Response<T> =
        serde_json::from_slice(response).context("reading GitHub's response")?;
    Ok(response.data)
}

/// lazygit's `parsePullRequestsResponse`.
fn pull_requests_in(found: Found) -> Vec<PullRequest> {
    found
        .repository
        .into_values()
        .flat_map(|connection| connection.edges)
        .map(|edge| edge.node.into())
        .collect()
}

impl From<Node> for PullRequest {
    /// A draft counts as such until it is closed.
    fn from(node: Node) -> Self {
        Self {
            head_ref_name: node.head_ref_name,
            head_owner: node
                .head_repository_owner
                .map_or_else(String::new, |owner| owner.login),
            number: node.number,
            title: node.title,
            state: match (node.state, node.is_draft) {
                (ApiState::Closed, _) => State::Closed,
                (_, true) => State::Draft,
                (ApiState::Open, false) => State::Open,
                (ApiState::Merged, false) => State::Merged,
            },
            checks: node
                .head_ref
                .and_then(|head| head.target?.status_check_rollup)
                .map(|rollup| rollup.state),
            url: node.url,
            provider: Provider::GitHub,
        }
    }
}

/// Why a request to GitHub failed, with what gh said.
#[derive(Debug, thiserror::Error)]
pub(crate) enum RequestError {
    /// GitHub didn't turn on auto-merge, as nothing is left to wait for.
    #[error("{0}")]
    AlreadyMergeable(String),
    /// An older GitHub Enterprise Server was asked about stacks.
    #[error("{0}")]
    NoStacks(String),
    #[error("{0}")]
    NotFound(String),
    #[error(transparent)]
    Other(#[from] anyhow::Error),
}

impl RequestError {
    /// The error that `said` is the text of, as gh gives no more than that.
    fn from_text(said: &str) -> Self {
        let says = |texts: &[&str]| texts.iter().any(|text| said.contains(text));
        if says(&[
            "is in clean status",
            "is in unstable status",
            "is in has_hooks status",
            // In a stack.
            "requested pull requests are already mergeable",
        ]) {
            Self::AlreadyMergeable(said.to_owned())
        } else if says(&[
            "Field 'stack' doesn't exist",
            "doesn't accept argument 'includeStack'",
        ]) {
            Self::NoStacks(said.to_owned())
        } else if says(&["(HTTP 404)"]) {
            Self::NotFound(said.to_owned())
        } else {
            Self::Other(anyhow!(said.to_owned()))
        }
    }
}

/// What gh prints when run as `command`, or nothing if `stdout` takes it elsewhere, killing it once
/// `timeout` has passed.
fn output_within(
    command: Command,
    stdout: Stdio,
    timeout: Duration,
) -> Result<Vec<u8>, RequestError> {
    let output = run_within(command, stdout, timeout)?;
    if output.status.success() {
        Ok(output.stdout)
    } else {
        let said = String::from_utf8_lossy(&output.stderr);
        Err(RequestError::from_text(said.trim()))
    }
}

/// Runs `command`, killing it once `timeout` has passed.
fn run_within(mut command: Command, stdout: Stdio, timeout: Duration) -> Result<Output> {
    let mut child = command
        .stdin(Stdio::null())
        .stdout(stdout)
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| format!("couldn't run {command:?}"))?;
    // Read as it runs, so that a full pipe can't stop it before it exits.
    let read = |pipe: Option<Box<dyn Read + Send>>| {
        std::thread::spawn(move || -> std::io::Result<Vec<u8>> {
            let mut read = Vec::new();
            if let Some(mut pipe) = pipe {
                pipe.read_to_end(&mut read)?;
            }
            Ok(read)
        })
    };
    let stdout = read(child.stdout.take().map(|pipe| Box::new(pipe) as _));
    let stderr = read(child.stderr.take().map(|pipe| Box::new(pipe) as _));
    let deadline = Instant::now() + timeout;
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if Instant::now() >= deadline {
            child.kill()?;
            child.wait()?;
            bail!("gh gave no answer within {timeout:?}");
        }
        const POLL: Duration = if cfg!(test) {
            Duration::from_millis(1)
        } else {
            Duration::from_millis(20)
        };
        std::thread::sleep(POLL);
    };
    let joined = |reader: std::thread::JoinHandle<std::io::Result<Vec<u8>>>| {
        reader
            .join()
            .map_err(|_| anyhow!("reading gh's output panicked"))?
            .context("reading gh's output")
    };
    Ok(Output {
        status,
        stdout: joined(stdout)?,
        stderr: joined(stderr)?,
    })
}

impl Forge for Gh {
    fn provider(&self) -> Provider {
        Provider::GitHub
    }

    fn no_remotes(&self) -> &'static str {
        "No remote is on GitHub with gh logged in to its host"
    }

    fn is_signed_in(&self, host: &str) -> Result<bool> {
        self.is_logged_in(host)
    }

    /// As `gh repo set-default` marks it, which lazygit's `ConfiguredBaseRemoteName` reads.
    fn base_setting(&self) -> BaseSetting {
        BaseSetting {
            key: "gh-resolved",
            value: "base",
        }
    }

    fn pull_requests(&self, repo: &HostedRepo, branches: &[String]) -> Result<Vec<PullRequest>> {
        Gh::pull_requests(self, repo, branches)
    }

    fn reviewable(&self, repo: &HostedRepo) -> Result<Vec<Reviewable>> {
        Gh::reviewable(self, repo)
    }

    fn threads(&self, pull_request: &Reviewable) -> Result<Threads> {
        Gh::threads(self, pull_request)
    }

    fn delete_pending_comment(&self, pull_request: &Reviewable, id: &str) -> Result<()> {
        Gh::delete_pending_comment(self, pull_request, id)
    }

    fn review(&self, request: &ReviewRequest) -> Result<()> {
        Gh::review(self, request)
    }

    fn merges(&self, pull_request: &Reviewable) -> Result<MergeOffer> {
        Gh::merges(self, pull_request)
    }

    fn builds_on(&self, repo: &HostedRepo, ids: &[String]) -> Result<Vec<BuildsOn>> {
        Gh::builds_on(self, repo, ids)
    }

    fn viewed_files(&self, pull_request: &Reviewable) -> Result<BTreeMap<String, ViewedState>> {
        Gh::viewed_files(self, pull_request)
    }

    fn mark_viewed(&self, pull_request: &Reviewable, paths: &[String], viewed: bool) -> Result<()> {
        Gh::mark_viewed(self, pull_request, paths, viewed)
    }

    fn image(&self, repo: &HostedRepo, url: &str) -> Result<Vec<u8>> {
        Gh::image(self, repo, url)
    }

    fn video(&self, repo: &HostedRepo, url: &str, directory: &Path) -> Result<PathBuf> {
        Gh::video(self, repo, url, directory)
    }

    /// lazygit's `githubPullRequestLineURL`.
    ///
    /// GitHub names the file by the SHA-256 of its path. It documents none of this; the form was
    /// read off the URLs its own pages carry (https://github.com/orgs/community/discussions/55764).
    fn line_url(
        &self,
        pull_request: &PullRequest,
        commits: &str,
        path: &str,
        line: Option<DiffLine>,
    ) -> String {
        let file: String = Sha256::digest(path.as_bytes())
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        let line = match line {
            Some(DiffLine::New(line)) => format!("R{line}"),
            Some(DiffLine::Old(line)) => format!("L{line}"),
            None => String::new(),
        };
        format!("{}/changes/{commits}#diff-{file}{line}", pull_request.url)
    }

    fn checks_url(&self, pull_request: &PullRequest) -> String {
        format!("{}/checks", pull_request.url.trim_end_matches('/'))
    }
}

/// A `gh` that runs the shell `script`, kept in `dir`.
#[cfg(all(test, unix))]
pub(crate) fn fake_gh(dir: &std::path::Path, script: &str) -> Result<Gh> {
    let path = dir.join("gh");
    poorgit_git::test_support::write_executable(&path, &format!("#!/bin/sh\n{script}"))?;
    Ok(Gh {
        program: path.into(),
        timeout: Duration::from_secs(5),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::forge::{Fetched, Forges, HostedRemote};
    use pretty_assertions::assert_eq;
    use std::sync::Arc;

    /// A gh that fails for any other host as the real one does.
    #[cfg(unix)]
    const LOGGED_IN_TO_GITHUB: &str =
        r#"[ "$4" = github.com ] || { echo "no oauth token found for $4" >&2; exit 1; }"#;

    #[test]
    fn loads_an_image_from_where_github_serves_it() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let gh = fake_gh(
            dir.path(),
            r#"case "$*" in
  "api markdown --hostname github.com -f mode=gfm -f context=me/repo -f text=![](<https://a.dev/cat>)")
    echo '<p><a href="x"><img src="https://camo.githubusercontent.com/cat?a=1&amp;b=2" alt=""></a></p>' ;;
  *text=*relative*) echo '<p><img src="/me/repo/cat"></p>' ;;
  *text=*elsewhere*) echo '<p><img src="https://notgithubusercontent.com/cat"></p>' ;;
  *text=*userinfo*) echo '<p><img src="https://evil.com@.githubusercontent.com/cat"></p>' ;;
  *text=*queryhost*) echo '<p><img src="https://evil.com?x=.githubusercontent.com/cat"></p>' ;;
  *text=*entityhost*) echo '<p><img src="https://evil.com&#64;.githubusercontent.com/cat"></p>' ;;
  "api --hostname github.com https://camo.githubusercontent.com/cat?a=1&b=2") printf 'an image' ;;
  *) exit 1 ;;
esac"#,
        )?;
        let repo = HostedRepo::of_remote("git@github.com:me/repo.git", &BTreeMap::new())?;
        assert_eq!(gh.image(&repo, "https://a.dev/cat")?, b"an image");
        for (url, refused) in [
            (
                "https://relative.dev",
                "GitHub shows no image for https://relative.dev",
            ),
            (
                "https://elsewhere.dev",
                "https://elsewhere.dev isn't served by GitHub",
            ),
            (
                "https://userinfo.dev",
                "https://userinfo.dev isn't served by GitHub",
            ),
            (
                "https://queryhost.dev",
                "https://queryhost.dev isn't served by GitHub",
            ),
            (
                "https://entityhost.dev",
                "https://entityhost.dev isn't served by GitHub",
            ),
            (
                "https://a.dev/>)",
                "https://a.dev/>) isn't the address of an image or video",
            ),
            (
                "https://a.dev/x)",
                "https://a.dev/x) isn't the address of an image or video",
            ),
            (
                "https://a.dev/\rfoo",
                "https://a.dev/\rfoo isn't the address of an image or video",
            ),
            (
                "file:///etc/passwd",
                "file:///etc/passwd isn't the address of an image or video",
            ),
        ] {
            let error = gh.image(&repo, url).map_err(|error| error.to_string());
            assert_eq!(error, Err(refused.into()), "{url}");
        }
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn saves_a_video_from_where_github_serves_it() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let gh = fake_gh(
            dir.path(),
            r#"at=https://private-user-images.githubusercontent.com
case "$*" in
  "api markdown --hostname github.com -f mode=gfm -f context=me/repo -f text=https://github.com/clip")
    echo "<details><video src=\"$at/clip.mp4?jwt=a&amp;b=2\" controls></video></details>" ;;
  *text=*picture) echo "<img src=\"$at/picture.png\">" ;;
  *text=*script) echo "<video src=\"$at/script.command?a=.mp4\">" ;;
  *text=*elsewhere) echo '<video src="https://evil.com/clip.mp4">' ;;
  *text=*gone) echo "<video src=\"$at/gone.mp4?jwt=secret\">" ;;
  "api --hostname github.com $at/clip.mp4?jwt=a&b=2") printf 'a video' ;;
  *) echo "Get \"$4\": no such host" >&2; exit 1 ;;
esac"#,
        )?;
        let videos = tempfile::tempdir()?;
        let repo = HostedRepo::of_remote("git@github.com:me/repo.git", &BTreeMap::new())?;
        let video = gh.video(&repo, "https://github.com/clip", videos.path())?;
        assert_eq!(std::fs::read(&video)?, b"a video");
        assert_eq!(video.extension(), Some("mp4".as_ref()));
        for (url, refused) in [
            (
                "https://github.com/picture",
                "GitHub shows no video for https://github.com/picture",
            ),
            (
                "https://github.com/script",
                "https://github.com/script isn't a kind of video that GitHub shows",
            ),
            (
                "https://github.com/elsewhere",
                "https://github.com/elsewhere isn't served by GitHub",
            ),
            (
                "https://github.com/gone",
                "Get \"https://github.com/gone\": no such host",
            ),
        ] {
            let error = gh.video(&repo, url, videos.path());
            let error = error.map_err(|error| error.to_string());
            assert_eq!(error, Err(refused.into()), "{url}");
        }
        assert_eq!(std::fs::read_dir(videos.path())?.count(), 1);
        Ok(())
    }

    /// lazygit's `TestGithubPullRequestLineURL`.
    #[test]
    fn links_a_line_of_a_pull_requests_diff() {
        let pull_request = PullRequest {
            url: "https://github.com/jesseduffield/lazygit/pull/1234".into(),
            ..pull_request("topic", "owner", 1234)
        };
        let hash = "1a2b3c4d5e6f7a8b9c0d1e2f3a4b5c6d7e8f9a0b";
        // The SHA-256 of exactly the path's bytes: no leading slash or trailing newline.
        let file = "067980d6efc4249367ceb61b0d93a00bca100a0ddb6d4a72b6dbb0eb9d3825cc";
        let page = format!("https://github.com/jesseduffield/lazygit/pull/1234/changes/{hash}");
        for (line, anchor) in [
            (Some(DiffLine::New(12)), "R12"),
            (Some(DiffLine::Old(34)), "L34"),
            (None, ""),
        ] {
            assert_eq!(
                Gh::from_env().line_url(&pull_request, hash, "dir/file1", line),
                format!("{page}#diff-{file}{anchor}")
            );
        }
    }

    fn pull_request(head: &str, owner: &str, number: u64) -> PullRequest {
        PullRequest {
            head_ref_name: head.into(),
            head_owner: owner.into(),
            number,
            title: format!("PR {number}"),
            state: State::Open,
            checks: None,
            url: format!("https://github.com/jesseduffield/lazygit/pull/{number}"),
            provider: Provider::GitHub,
        }
    }

    /// lazygit's `TestParsePullRequestsResponse`.
    #[test]
    fn reads_the_pull_requests_of_each_branch() -> Result<()> {
        let response = br#"{
  "data": {
    "repository": {
      "a1": {"edges": [{"node": {
        "title": "Add feature",
        "headRefName": "feature",
        "number": 42,
        "url": "https://github.com/jesseduffield/lazygit/pull/42",
        "headRepositoryOwner": {"login": "contributor"},
        "state": "OPEN",
        "isDraft": false,
        "headRef": {"target": {"statusCheckRollup": {"state": "SUCCESS"}}}
      }}]},
      "a2": {"edges": [
        {"node": {
          "title": "Draft feature",
          "headRefName": "draft-feature",
          "number": 43,
          "url": "https://github.com/jesseduffield/lazygit/pull/43",
          "headRepositoryOwner": {"login": "contributor"},
          "state": "OPEN",
          "isDraft": true,
          "headRef": null
        }},
        {"node": {
          "title": "Closed draft",
          "headRefName": "draft-feature",
          "number": 41,
          "url": "https://github.com/jesseduffield/lazygit/pull/41",
          "headRepositoryOwner": null,
          "state": "CLOSED",
          "isDraft": true,
          "headRef": {"target": {}}
        }}
      ]}
    }
  }
}"#;
        assert_eq!(
            pull_requests_in(parse_response(response)?),
            [
                PullRequest {
                    head_ref_name: "feature".into(),
                    head_owner: "contributor".into(),
                    number: 42,
                    title: "Add feature".into(),
                    state: State::Open,
                    checks: Some(Checks::Success),
                    url: "https://github.com/jesseduffield/lazygit/pull/42".into(),
                    provider: Provider::GitHub,
                },
                PullRequest {
                    head_ref_name: "draft-feature".into(),
                    head_owner: "contributor".into(),
                    number: 43,
                    title: "Draft feature".into(),
                    state: State::Draft,
                    checks: None,
                    url: "https://github.com/jesseduffield/lazygit/pull/43".into(),
                    provider: Provider::GitHub,
                },
                PullRequest {
                    head_ref_name: "draft-feature".into(),
                    head_owner: String::new(),
                    number: 41,
                    title: "Closed draft".into(),
                    state: State::Closed,
                    checks: None,
                    url: "https://github.com/jesseduffield/lazygit/pull/41".into(),
                    provider: Provider::GitHub,
                },
            ]
        );
        let none = parse_response(br#"{"data":{"repository":{}}}"#)?;
        assert_eq!(pull_requests_in(none), []);
        assert!(parse_response::<Found>(br#"{"data":"#).is_err());
        Ok(())
    }

    #[test]
    fn asks_for_each_branch_by_a_variable() {
        let query = query(2);
        assert!(
            query.starts_with(
                "query($owner: String!, $repo: String!, $branch1: String!, $branch2: String!) {"
            ),
            "{query}"
        );
        assert!(
            query.contains("    a2: pullRequests(first: 5, headRefName: $branch2, "),
            "{query}"
        );
        // Only the checks taken together, as lazygit's
        // `TestFetchPullRequestsQueryFetchesOnlyAggregateCheckState`.
        assert!(query.contains("statusCheckRollup { state }"), "{query}");
        assert!(!query.contains("contexts"), "{query}");
    }

    #[test]
    fn keeps_only_the_remotes_on_github() {
        let services = BTreeMap::from([("ghe.work".to_owned(), "github:ghe.work".to_owned())]);
        let forges = Forges::new(vec![Arc::new(Gh::from_env())]);
        let remotes = forges.remotes(
            [
                ("origin", "git@github.com:me/repo.git"),
                ("lab", "git@gitlab.com:me/repo.git"),
                ("work", "git@ghe.work:team/repo.git"),
                ("local", "/somewhere/else"),
            ],
            &services,
        );
        let found: Vec<_> = remotes
            .iter()
            .map(|remote| {
                let repo = &remote.repo;
                (
                    remote.name.as_str(),
                    repo.web_domain.as_str(),
                    repo.owner.as_str(),
                )
            })
            .collect();
        assert_eq!(
            found,
            [("origin", "github.com", "me"), ("work", "ghe.work", "team")]
        );
    }

    #[cfg(unix)]
    #[test]
    fn fetches_through_gh_api() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let args = dir.path().join("args");
        let gh = fake_gh(
            dir.path(),
            &format!(
                "for arg in \"$@\"; do printf '%s\\n' \"$arg\" | head -n 1; done >> {}\n\
                 echo '{{\"data\":{{\"repository\":{{\"a1\":{{\"edges\":[]}}}}}}}}'",
                args.display()
            ),
        )?;
        let repo = HostedRepo::of_remote("git@github.com:me/repo.git", &BTreeMap::new())?;
        assert_eq!(gh.pull_requests(&repo, &["topic".into()])?, []);
        assert_eq!(
            std::fs::read_to_string(&args)?,
            "api\ngraphql\n--hostname\ngithub.com\n-f\nquery=query($owner: String!, $repo: \
             String!, $branch1: String!) {\n-f\nowner=me\n-f\nrepo=repo\n-f\nbranch1=topic\n"
        );
        // Twenty-one branches go ten to a request.
        std::fs::remove_file(&args)?;
        let branches: Vec<String> = (0..21).map(|index| format!("b{index}")).collect();
        gh.pull_requests(&repo, &branches)?;
        let requests = std::fs::read_to_string(&args)?.matches("graphql").count();
        assert_eq!(requests, 3);
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn says_why_gh_failed_and_gives_up_on_a_slow_one() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let repo = HostedRepo::of_remote("git@github.com:me/repo.git", &BTreeMap::new())?;
        let gh = fake_gh(dir.path(), "echo 'API rate limit exceeded' >&2; exit 1")?;
        let error = gh
            .pull_requests(&repo, &["topic".into()])
            .map_err(|e| e.to_string());
        assert_eq!(error, Err("API rate limit exceeded".into()));
        let mut gh = fake_gh(dir.path(), "sleep 5")?;
        gh.timeout = Duration::from_millis(100);
        let error = gh
            .pull_requests(&repo, &["topic".into()])
            .map_err(|e| e.to_string());
        assert_eq!(error, Err("gh gave no answer within 100ms".into()));
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn fetches_from_the_base_of_the_remotes_gh_is_logged_in_to() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let gh = fake_gh(dir.path(), LOGGED_IN_TO_GITHUB)?;
        let forges = Forges::new(vec![Arc::new(gh)]);
        let remote = |name, host| HostedRemote {
            name: String::from(name),
            repo: HostedRepo {
                provider: Provider::GitHub,
                web_domain: String::from(host),
                owner: "me".into(),
                name: "repo".into(),
                url: format!("https://{host}/me/repo"),
            },
        };
        let (origin, other) = (
            remote("origin", "github.com"),
            remote("other", "github.com"),
        );
        let work = remote("upstream", "ghe.work");
        let fetch = |remotes: &[&HostedRemote], marked: Option<&str>| {
            forges.fetch_from_base(
                remotes.iter().map(|&remote| remote.clone()).collect(),
                |key| {
                    assert_eq!(key, "gh-resolved");
                    Ok(marked.map(str::to_owned))
                },
                |_, base| Ok(base.name.clone()),
            )
        };
        assert_eq!(fetch(&[&work], None)?, Fetched::NoRemotes);
        assert_eq!(
            fetch(&[&work, &origin], None)?,
            Fetched::Found("origin".into())
        );
        assert_eq!(
            fetch(&[&origin, &other], Some("other"))?,
            Fetched::Found("other".into())
        );
        assert_eq!(
            fetch(&[&origin, &work, &other], None)?,
            Fetched::AskBase(vec![origin.clone(), other.clone()])
        );
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn is_logged_in_where_gh_has_a_token() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let gh = fake_gh(dir.path(), LOGGED_IN_TO_GITHUB)?;
        assert!(gh.is_logged_in("github.com")?);
        assert!(!gh.is_logged_in("ghe.work")?);
        let missing = Gh {
            program: dir.path().join("missing").into(),
            timeout: Duration::from_secs(1),
        };
        assert!(!missing.is_logged_in("github.com")?);
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn says_why_gh_cannot_tell_whether_it_is_logged_in() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let gh = fake_gh(dir.path(), "echo 'env: node: No such file' >&2; exit 127")?;
        let forges = Forges::new(vec![Arc::new(gh)]);
        let remotes = forges.remotes([("origin", "git@github.com:me/repo.git")], &BTreeMap::new());
        let error = forges
            .fetch_from_base(remotes, |_| Ok(None), |_, _| Ok(()))
            .err()
            .context("a gh that fails isn't one that is logged out")?;
        assert_eq!(
            format!("{error:#}"),
            "gh couldn't say whether it is logged in to github.com (exit status: 127): \
             env: node: No such file"
        );
        Ok(())
    }
}

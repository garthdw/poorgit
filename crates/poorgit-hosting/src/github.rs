//! The pull requests of a repository's branches on GitHub, fetched through `gh`, as lazygit's
//! `GitHubCommands` fetches them.

use std::collections::{BTreeMap, HashMap};
use std::ffi::OsString;
use std::io::Read;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, anyhow, bail, ensure};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use sha2::{Digest, Sha256};

use crate::pull_request::{Checks, DiffLine, PullRequest, State};
use crate::{HostedRepo, Provider};

mod review;

/// A remote whose repository is on GitHub, or on a GitHub Enterprise host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GithubRemote {
    pub name: String,
    pub repo: HostedRepo,
}

impl GithubRemote {
    /// Those of `remotes`, by name and URL, that are on GitHub, as `services` may also say.
    pub fn of<'a>(
        remotes: impl IntoIterator<Item = (&'a str, &'a str)>,
        services: &BTreeMap<String, String>,
    ) -> Vec<Self> {
        remotes
            .into_iter()
            .filter_map(|(name, url)| {
                // A remote on another service, or none, has no pull requests to show.
                let repo = HostedRepo::of_remote(url, services).ok()?;
                (repo.provider == Provider::GitHub).then(|| Self {
                    name: name.to_owned(),
                    repo,
                })
            })
            .collect()
    }
}

/// lazygit's `getGithubBaseRemote`: the remote whose repository pull requests are made into.
/// That is the one `gh repo set-default` chose, `configured`, else the only one, else
/// `upstream`, as the parent of a fork is often called.
fn base_remote<'a>(
    remotes: &'a [GithubRemote],
    configured: Option<&str>,
) -> Option<&'a GithubRemote> {
    let named = |name: &str| remotes.iter().find(|remote| remote.name == name);
    match (configured, remotes) {
        (Some(name), _) => named(name),
        (None, [only]) => Some(only),
        (None, _) => named("upstream"),
    }
}

/// What was fetched from the repository that pull requests go into.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Fetched<T> {
    Found(T),
    /// No remote is on GitHub with gh logged in to its host.
    NoRemotes,
    /// Several remotes are, and none of them is known to be the one pull requests go into.
    AskBase(Vec<GithubRemote>),
}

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
    /// are just no pull requests to show.
    fn is_logged_in(&self, host: &str) -> bool {
        Command::new(&self.program)
            .args(["auth", "token", "--hostname", host])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|status| status.success())
    }

    /// lazygit's `refreshGithubPullRequests`: what `fetch` gets from the one of `remotes` that pull
    /// requests go into, of those gh is logged in to the hosts of. `configured` reads the one
    /// `gh repo set-default` chose.
    pub fn fetch_from_base<T>(
        &self,
        remotes: Vec<GithubRemote>,
        configured: impl FnOnce() -> Result<Option<String>>,
        fetch: impl FnOnce(&GithubRemote) -> Result<T>,
    ) -> Result<Fetched<T>> {
        let mut logged_in = HashMap::new();
        let remotes: Vec<_> = remotes
            .into_iter()
            .filter(|remote| {
                let host = &remote.repo.web_domain;
                *logged_in
                    .entry(host.clone())
                    .or_insert_with(|| self.is_logged_in(host))
            })
            .collect();
        if remotes.is_empty() {
            return Ok(Fetched::NoRemotes);
        }
        let configured = configured()?;
        Ok(match base_remote(&remotes, configured.as_deref()) {
            Some(base) => Fetched::Found(fetch(base)?),
            None => Fetched::AskBase(remotes),
        })
    }

    /// lazygit's `FetchRecentPRs`: the newest few pull requests from each of `branches`, by
    /// their names on the remotes they are on, into `repo`. Up to five requests go at a time,
    /// each for at least ten branches.
    pub fn pull_requests(
        &self,
        repo: &HostedRepo,
        branches: &[String],
    ) -> Result<Vec<PullRequest>> {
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
    ) -> Result<T> {
        let mut command = Command::new(&self.program);
        command
            .args(["api", "graphql", "--hostname", host])
            .arg("-f")
            .arg(format!("query={query}"));
        for (name, value) in variables {
            command.arg("-f").arg(format!("{name}={value}"));
        }
        parse_response(&output_within(command, self.timeout)?)
    }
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
        }
    }
}

/// Runs `command` for its standard output, killing it once `timeout` has passed.
fn output_within(mut command: Command, timeout: Duration) -> Result<Vec<u8>> {
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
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
        std::thread::sleep(Duration::from_millis(20));
    };
    let joined = |reader: std::thread::JoinHandle<std::io::Result<Vec<u8>>>| {
        reader
            .join()
            .map_err(|_| anyhow!("reading gh's output panicked"))?
            .context("reading gh's output")
    };
    let (stdout, stderr) = (joined(stdout)?, joined(stderr)?);
    ensure!(
        status.success(),
        "{}",
        String::from_utf8_lossy(&stderr).trim()
    );
    Ok(stdout)
}

/// lazygit's `githubPullRequestLineURL`: the page of `pull_request` that shows the diff of
/// `commits`, at `line` of the file at `path`, relative to the repository, or at the file.
///
/// GitHub names the file by the SHA-256 of its path. It documents none of this; the form was
/// read off the URLs its own pages carry (https://github.com/orgs/community/discussions/55764).
pub fn line_url(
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

/// The page of `pull_request` that lists its checks.
pub fn checks_url(pull_request: &PullRequest) -> String {
    format!("{}/checks", pull_request.url.trim_end_matches('/'))
}

/// A `gh` that runs the shell `script`, kept in `dir`.
#[cfg(all(test, unix))]
pub(crate) fn fake_gh(dir: &std::path::Path, script: &str) -> Result<Gh> {
    use std::os::unix::fs::PermissionsExt as _;
    let path = dir.join("gh");
    std::fs::write(&path, format!("#!/bin/sh\n{script}"))?;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))?;
    Ok(Gh {
        program: path.into(),
        timeout: Duration::from_secs(5),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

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
                line_url(&pull_request, hash, "dir/file1", line),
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
        }
    }

    fn github_remote(name: &str, url: &str) -> Result<GithubRemote> {
        Ok(GithubRemote {
            name: name.into(),
            repo: HostedRepo::of_remote(url, &BTreeMap::new())?,
        })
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
                },
                PullRequest {
                    head_ref_name: "draft-feature".into(),
                    head_owner: "contributor".into(),
                    number: 43,
                    title: "Draft feature".into(),
                    state: State::Draft,
                    checks: None,
                    url: "https://github.com/jesseduffield/lazygit/pull/43".into(),
                },
                PullRequest {
                    head_ref_name: "draft-feature".into(),
                    head_owner: String::new(),
                    number: 41,
                    title: "Closed draft".into(),
                    state: State::Closed,
                    checks: None,
                    url: "https://github.com/jesseduffield/lazygit/pull/41".into(),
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

    /// lazygit's `TestGetGithubBaseRemote`.
    #[test]
    fn takes_the_base_remote_gh_chose_else_the_only_one_else_upstream() -> Result<()> {
        let origin = github_remote("origin", "git@github.com:me/repo.git")?;
        let upstream = github_remote("upstream", "git@github.com:them/repo.git")?;
        let other = github_remote("other", "git@github.com:other/repo.git")?;
        let names = |remotes: &[GithubRemote], configured| {
            base_remote(remotes, configured).map(|remote| remote.name.clone())
        };
        let both = [origin.clone(), upstream.clone()];
        assert_eq!(names(&both, Some("origin")), Some("origin".into()));
        assert_eq!(names(&both, Some("gone")), None);
        assert_eq!(names(&both, None), Some("upstream".into()));
        assert_eq!(
            names(std::slice::from_ref(&origin), None),
            Some("origin".into())
        );
        assert_eq!(names(&[origin, other], None), None);
        assert_eq!(names(&[], None), None);
        Ok(())
    }

    #[test]
    fn keeps_only_the_remotes_on_github() {
        let services = BTreeMap::from([("ghe.work".to_owned(), "github:ghe.work".to_owned())]);
        let remotes = GithubRemote::of(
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
        let gh = fake_gh(dir.path(), "[ \"$4\" = github.com ]")?;
        let remote = |name, host| GithubRemote {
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
        let fetch = |remotes: &[&GithubRemote], configured: Option<&str>| {
            gh.fetch_from_base(
                remotes.iter().map(|&remote| remote.clone()).collect(),
                || Ok(configured.map(str::to_owned)),
                |base| Ok(base.name.clone()),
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
        let gh = fake_gh(dir.path(), "[ \"$4\" = github.com ]")?;
        assert!(gh.is_logged_in("github.com"));
        assert!(!gh.is_logged_in("ghe.work"));
        let missing = Gh {
            program: dir.path().join("missing").into(),
            timeout: Duration::from_secs(1),
        };
        assert!(!missing.is_logged_in("github.com"));
        Ok(())
    }
}

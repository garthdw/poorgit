//! A repository's pages on its hosting service, such as GitHub, found from a remote's URL as
//! lazygit's `hosting_service` finds them.

use std::collections::BTreeMap;

use anyhow::{Result, anyhow, bail};
use regex::{Captures, Regex};
use serde::{Deserialize, Serialize};

pub mod forge;
#[cfg(feature = "github")]
pub mod github;
pub mod pull_request;

/// Named as `services` names them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Provider {
    #[serde(rename = "github")]
    GitHub,
    #[serde(rename = "bitbucket")]
    Bitbucket,
    #[serde(rename = "gitlab")]
    GitLab,
    #[serde(rename = "azuredevops")]
    AzureDevOps,
    #[serde(rename = "bitbucketServer")]
    BitbucketServer,
    #[serde(rename = "gitea")]
    Gitea,
    #[serde(rename = "codeberg")]
    Codeberg,
}

/// The hosting services lazygit knows by the domain in a remote's URL, each served from that
/// same domain.
const KNOWN_DOMAINS: [(&str, Provider); 6] = [
    ("github.com", Provider::GitHub),
    ("bitbucket.org", Provider::Bitbucket),
    ("gitlab.com", Provider::GitLab),
    ("dev.azure.com", Provider::AzureDevOps),
    ("try.gitea.io", Provider::Gitea),
    ("codeberg.org", Provider::Codeberg),
];

/// The remote URLs of a repository that sits under its owner: SSH or HTTP(S), and scp-like.
const OWNER_REPO_URLS: &[&str] = &[
    r"^(?:https?|ssh)://[^/]+/(?P<owner>.*)/(?P<repo>.*?)(?:\.git)?$",
    r"^(.*?@)?.*:/*(?P<owner>.*)/(?P<repo>.*?)(?:\.git)?$",
];

impl Provider {
    const ALL: [Self; 7] = [
        Self::GitHub,
        Self::Bitbucket,
        Self::GitLab,
        Self::AzureDevOps,
        Self::BitbucketServer,
        Self::Gitea,
        Self::Codeberg,
    ];

    /// Its name in `services`.
    fn name(self) -> &'static str {
        match self {
            Self::GitHub => "github",
            Self::Bitbucket => "bitbucket",
            Self::GitLab => "gitlab",
            Self::AzureDevOps => "azuredevops",
            Self::BitbucketServer => "bitbucketServer",
            Self::Gitea => "gitea",
            Self::Codeberg => "codeberg",
        }
    }

    /// The remote URLs it has, which capture the parts its repositories' URLs are built from.
    fn remote_urls(self) -> &'static [&'static str] {
        match self {
            Self::Bitbucket => &[
                r"^(?:https?|ssh)://.*/(?P<owner>.*)/(?P<repo>.*?)(?:\.git)?$",
                r"^.*@.*:/*(?P<owner>.*)/(?P<repo>.*?)(?:\.git)?$",
            ],
            Self::AzureDevOps => &[
                r"^.+@vs-ssh\.visualstudio\.com[:/](?:v3/)?(?P<org>[^/]+)/(?P<project>[^/]+)/(?P<repo>[^/]+?)(?:\.git)?$",
                r"^git@ssh.dev.azure.com.*/(?P<org>.*)/(?P<project>.*)/(?P<repo>.*?)(?:\.git)?$",
                r"^https://.*@dev.azure.com/(?P<org>.*?)/(?P<project>.*?)/_git/(?P<repo>.*?)(?:\.git)?$",
                r"^https://.*/(?P<org>.*?)/(?P<project>.*?)/_git/(?P<repo>.*?)(?:\.git)?$",
            ],
            Self::BitbucketServer => &[
                r"^ssh://git@.*/(?P<project>.*)/(?P<repo>.*?)(?:\.git)?$",
                r"^https://.*/scm/(?P<project>.*)/(?P<repo>.*?)(?:\.git)?$",
            ],
            Self::GitHub | Self::GitLab | Self::Gitea | Self::Codeberg => OWNER_REPO_URLS,
        }
    }

    fn repo_url(self, web_domain: &str, remote_url: &Captures) -> String {
        let part = |name| remote_url.name(name).map_or("", |part| part.as_str());
        match self {
            Self::AzureDevOps => format!(
                "https://{web_domain}/{}/{}/_git/{}",
                part("org"),
                part("project"),
                part("repo")
            ),
            Self::BitbucketServer => format!(
                "https://{web_domain}/projects/{}/repos/{}",
                part("project"),
                part("repo")
            ),
            _ => format!("https://{web_domain}/{}/{}", part("owner"), part("repo")),
        }
    }

    /// The path, under a repository's URL, of the page that creates a pull request from branch
    /// `from` into `to`, or into the default branch. Both are escaped.
    fn pull_request_path(self, from: &str, to: Option<&str>) -> String {
        match (self, to) {
            (Self::GitHub, None) => format!("/compare/{from}?expand=1"),
            (Self::GitHub, Some(to)) => format!("/compare/{to}...{from}?expand=1"),
            (Self::Bitbucket, None) => format!("/pull-requests/new?source={from}&t=1"),
            (Self::Bitbucket, Some(to)) => {
                format!("/pull-requests/new?source={from}&dest={to}&t=1")
            }
            (Self::GitLab, None) => {
                format!("/-/merge_requests/new?merge_request%5Bsource_branch%5D={from}")
            }
            (Self::GitLab, Some(to)) => format!(
                "/-/merge_requests/new?merge_request%5Bsource_branch%5D={from}\
                 &merge_request%5Btarget_branch%5D={to}"
            ),
            (Self::AzureDevOps, None) => format!("/pullrequestcreate?sourceRef={from}"),
            (Self::AzureDevOps, Some(to)) => {
                format!("/pullrequestcreate?sourceRef={from}&targetRef={to}")
            }
            (Self::BitbucketServer, None) => format!("/pull-requests?create&sourceBranch={from}"),
            (Self::BitbucketServer, Some(to)) => {
                format!("/pull-requests?create&targetBranch={to}&sourceBranch={from}")
            }
            (Self::Gitea | Self::Codeberg, None) => format!("/compare/{from}"),
            (Self::Gitea | Self::Codeberg, Some(to)) => format!("/compare/{to}...{from}"),
        }
    }

    /// The path, under a repository's URL, of the page of the commit whose whole hash is `hash`.
    fn commit_path(self, hash: &str) -> String {
        match self {
            Self::Bitbucket | Self::BitbucketServer => format!("/commits/{hash}"),
            Self::GitLab => format!("/-/commit/{hash}"),
            Self::GitHub | Self::AzureDevOps | Self::Gitea | Self::Codeberg => {
                format!("/commit/{hash}")
            }
        }
    }
}

/// A repository on a hosting service.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostedRepo {
    pub provider: Provider,
    /// Where its web pages are served, such as `github.com` or an Enterprise host.
    pub web_domain: String,
    /// The account it sits under, such as `jesseduffield`; empty on Azure DevOps and Bitbucket
    /// Server, whose repositories sit under projects instead.
    pub owner: String,
    /// Its name, such as `lazygit`.
    pub name: String,
    /// Its web page, such as `https://github.com/jesseduffield/lazygit`.
    pub url: String,
}

impl HostedRepo {
    /// The repository a remote at `remote_url` is, found by the first of the domains lazygit
    /// knows, then of `services`, that its host is in, or else is an SSH alias of. `services` is
    /// lazygit's setting of that name: it maps such a domain to `provider:webDomain`.
    pub fn of_remote(remote_url: &str, services: &BTreeMap<String, String>) -> Result<Self> {
        let mut domains: Vec<(&str, Provider, &str)> = KNOWN_DOMAINS
            .iter()
            .map(|&(domain, provider)| (domain, provider, domain))
            .collect();
        let mut malformed = Vec::new();
        for (git_domain, service) in services {
            match parse_service(service) {
                Ok((provider, web_domain)) => domains.push((git_domain, provider, web_domain)),
                Err(error) => malformed.push(error.to_string()),
            }
        }
        let host = remote_host(remote_url);
        let Some(&(_, provider, web_domain)) = domains
            .iter()
            .find(|(git_domain, ..)| host.is_some_and(|host| host_matches(host, git_domain)))
            .or_else(|| {
                let alias = host.filter(|_| !remote_url.starts_with("http"))?;
                domains
                    .iter()
                    .find(|(git_domain, ..)| is_ssh_alias(alias, git_domain))
            })
        else {
            // A malformed service may be the one meant for this remote.
            bail!(
                "{}",
                [vec!["Unsupported git service".to_owned()], malformed]
                    .concat()
                    .join("\n")
            );
        };
        for pattern in provider.remote_urls() {
            if let Some(captures) = Regex::new(pattern)?.captures(remote_url) {
                let part = |name| captures.name(name).map_or("", |part| part.as_str());
                return Ok(Self {
                    provider,
                    web_domain: web_domain.to_owned(),
                    owner: part("owner").to_owned(),
                    name: part("repo").to_owned(),
                    url: provider.repo_url(web_domain, &captures),
                });
            }
        }
        bail!("Failed to parse repo information from url")
    }

    /// The page that creates a pull request from branch `from` into `to`, or into the default
    /// branch, each named as it is on the remote.
    pub fn pull_request_url(&self, from: &str, to: Option<&str>) -> String {
        let to = to.map(query_escape);
        let path = self
            .provider
            .pull_request_path(&query_escape(from), to.as_deref());
        format!("{}{path}", self.url)
    }

    /// The page of the commit whose whole hash is `hash`.
    pub fn commit_url(&self, hash: &str) -> String {
        format!("{}{}", self.url, self.provider.commit_path(hash))
    }
}

/// Whether `host` equals `domain` or is a subdomain of it, ignoring ASCII case.
pub(crate) fn host_matches(host: &str, domain: &str) -> bool {
    let host = host.to_ascii_lowercase();
    let domain = domain.to_ascii_lowercase();
    host == domain
        || host
            .strip_suffix(&domain)
            .is_some_and(|prefix| prefix.ends_with('.'))
}

/// Whether `host` is `domain` with a suffix, such as `github.com-work`, as `~/.ssh/config` often
/// names a second account. A dot in the suffix could make it a real host of somebody else's.
fn is_ssh_alias(host: &str, domain: &str) -> bool {
    host.to_ascii_lowercase()
        .strip_prefix(&domain.to_ascii_lowercase())
        .is_some_and(|suffix| suffix.starts_with('-') && !suffix.contains('.'))
}

/// The host (without userinfo or numeric port) named by a git remote URL.
fn remote_host(remote_url: &str) -> Option<&str> {
    let authority = if let Some((_, rest)) = remote_url.split_once("://") {
        rest.split(['/', '?', '#']).next()?
    } else {
        let (before_colon, _) = remote_url.split_once(':')?;
        if before_colon.contains('/') {
            return None;
        }
        before_colon
    };
    let host_port = authority
        .rsplit_once('@')
        .map_or(authority, |(_, host)| host);
    let host = if let Some(rest) = host_port.strip_prefix('[') {
        rest.split_once(']').map_or(host_port, |(ipv6, _)| ipv6)
    } else {
        host_port.split(':').next().unwrap_or(host_port)
    };
    (!host.is_empty()).then_some(host)
}

/// A `services` value, `provider:webDomain`, the web domain perhaps with a port.
fn parse_service(service: &str) -> Result<(Provider, &str)> {
    let Some((name, web_domain)) = service
        .split_once(':')
        .filter(|(_, web_domain)| web_domain.matches(':').count() <= 1)
    else {
        bail!(
            "Unexpected format for git service: '{service}'. Expected something like \
             'github.com:github.com'"
        );
    };
    let provider = Provider::ALL
        .into_iter()
        .find(|provider| provider.name() == name)
        .ok_or_else(|| {
            let names: Vec<_> = Provider::ALL
                .iter()
                .map(|provider| provider.name())
                .collect();
            anyhow!(
                "Unknown git service type: '{name}'. Expected one of {}",
                names.join(", ")
            )
        })?;
    Ok((provider, web_domain))
}

/// `text` escaped as Go's `url.QueryEscape`, which lazygit escapes branch names with, does.
fn query_escape(text: &str) -> String {
    let mut escaped = String::new();
    for byte in text.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                escaped.push(char::from(byte));
            }
            b' ' => escaped.push('+'),
            _ => escaped += &format!("%{byte:02X}"),
        }
    }
    escaped
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::Context as _;
    use pretty_assertions::assert_eq;

    fn pull_request_url(
        remote_url: &str,
        services: &[(&str, &str)],
        from: &str,
        to: Option<&str>,
    ) -> Result<String> {
        let services = services
            .iter()
            .map(|&(domain, service)| (domain.to_owned(), service.to_owned()))
            .collect();
        Ok(HostedRepo::of_remote(remote_url, &services)?.pull_request_url(from, to))
    }

    /// A remote's URL, the services, the branch a pull request is from and the one it is into,
    /// and the URL that creates it.
    type Case<'a> = (
        &'a str,
        &'a [(&'a str, &'a str)],
        &'a str,
        Option<&'a str>,
        String,
    );

    /// lazygit's `TestGetPullRequestURL`.
    #[test]
    fn builds_the_urls_lazygit_does() -> Result<()> {
        let bitbucket = "https://bitbucket.org/johndoe/social_network/pull-requests/new";
        let github = "https://github.com/peter/calculator/compare";
        let gitlab = "https://gitlab.com/peter/calculator/-/merge_requests/new";
        let nested_gitlab = "https://gitlab.com/peter/public/calculator/-/merge_requests/new";
        let azure = "https://dev.azure.com/myorg/myproject/_git/myrepo/pullrequestcreate";
        let bitbucket_server =
            "https://mycompany.bitbucket.com/projects/myproject/repos/myrepo/pull-requests";
        let gitea = "https://mycompany.gitea.io/myproject/myrepo/compare";
        let codeberg = "https://codeberg.org/johndoe/myrepo/compare";
        let azure_server = &[(
            "mycompany.azuredevops.com",
            "azuredevops:mycompany.azuredevops.com",
        )][..];
        let bitbucket_server_service = &[(
            "mycompany.bitbucket.com",
            "bitbucketServer:mycompany.bitbucket.com",
        )][..];
        let gitea_service = &[("mycompany.gitea.io", "gitea:mycompany.gitea.io")][..];
        let cases: &[Case] = &[
            (
                "git@bitbucket.org:johndoe/social_network.git",
                &[],
                "feature/profile-page",
                None,
                format!("{bitbucket}?source=feature%2Fprofile-page&t=1"),
            ),
            (
                "git@bitbucket.org:/johndoe/social_network.git",
                &[],
                "feature/profile-page",
                None,
                format!("{bitbucket}?source=feature%2Fprofile-page&t=1"),
            ),
            (
                "https://my_username@bitbucket.org/johndoe/social_network.git",
                &[],
                "feature/events",
                None,
                format!("{bitbucket}?source=feature%2Fevents&t=1"),
            ),
            (
                "git@github.com:peter/calculator.git",
                &[],
                "feature/sum-operation",
                None,
                format!("{github}/feature%2Fsum-operation?expand=1"),
            ),
            (
                "github:peter/calculator.git",
                &[("github", "github:github.com")],
                "feature/sum-operation",
                None,
                format!("{github}/feature%2Fsum-operation?expand=1"),
            ),
            (
                "git@github.com:/peter/calculator.git",
                &[],
                "feature/sum-operation",
                None,
                format!("{github}/feature%2Fsum-operation?expand=1"),
            ),
            (
                "https://github.com/peter/calculator.git",
                &[],
                "feature/sum-operation",
                None,
                format!("{github}/feature%2Fsum-operation?expand=1"),
            ),
            (
                "git@bitbucket.org:johndoe/social_network.git",
                &[],
                "feature/profile-page/avatar",
                Some("feature/profile-page"),
                format!(
                    "{bitbucket}?source=feature%2Fprofile-page%2Favatar\
                     &dest=feature%2Fprofile-page&t=1"
                ),
            ),
            (
                "https://my_username@bitbucket.org/johndoe/social_network.git",
                &[],
                "feature/remote-events",
                Some("feature/events"),
                format!("{bitbucket}?source=feature%2Fremote-events&dest=feature%2Fevents&t=1"),
            ),
            (
                "git@github.com:peter/calculator.git",
                &[],
                "feature/sum-operation",
                Some("feature/operations"),
                format!("{github}/feature%2Foperations...feature%2Fsum-operation?expand=1"),
            ),
            (
                "ssh://org-12345@github.com:peter/calculator.git",
                &[],
                "feature/sum-operation",
                Some("feature/operations"),
                format!("{github}/feature%2Foperations...feature%2Fsum-operation?expand=1"),
            ),
            (
                "https://github.com/peter/calculator.git",
                &[],
                "feature/sum-operation",
                Some("feature/operations"),
                format!("{github}/feature%2Foperations...feature%2Fsum-operation?expand=1"),
            ),
            (
                "git@gitlab.com:peter/calculator.git",
                &[],
                "feature/ui",
                None,
                format!("{gitlab}?merge_request%5Bsource_branch%5D=feature%2Fui"),
            ),
            (
                "gitlab:peter/calculator.git",
                &[("gitlab", "gitlab:gitlab.com")],
                "feature/ui",
                None,
                format!("{gitlab}?merge_request%5Bsource_branch%5D=feature%2Fui"),
            ),
            (
                "git@gitlab.com:/peter/calculator.git",
                &[],
                "feature/ui",
                None,
                format!("{gitlab}?merge_request%5Bsource_branch%5D=feature%2Fui"),
            ),
            (
                "git@gitlab.com:peter/public/calculator.git",
                &[],
                "feature/ui",
                None,
                format!("{nested_gitlab}?merge_request%5Bsource_branch%5D=feature%2Fui"),
            ),
            (
                "git@gitlab.com:/peter/public/calculator.git",
                &[],
                "feature/ui",
                None,
                format!("{nested_gitlab}?merge_request%5Bsource_branch%5D=feature%2Fui"),
            ),
            (
                "https://gitlab.com/peter/public/calculator.git",
                &[],
                "feature/ui",
                None,
                format!("{nested_gitlab}?merge_request%5Bsource_branch%5D=feature%2Fui"),
            ),
            (
                "git@gitlab.com:peter/calculator.git",
                &[],
                "feature/commit-ui",
                Some("epic/ui"),
                format!(
                    "{gitlab}?merge_request%5Bsource_branch%5D=feature%2Fcommit-ui\
                     &merge_request%5Btarget_branch%5D=epic%2Fui"
                ),
            ),
            (
                "https://gitlab.com/peter/public/calculator.git",
                &[],
                "feature/commit-ui",
                Some("epic/ui"),
                format!(
                    "{nested_gitlab}?merge_request%5Bsource_branch%5D=feature%2Fcommit-ui\
                     &merge_request%5Btarget_branch%5D=epic%2Fui"
                ),
            ),
            (
                "john@bitbucket.org:johndoe/social_network.git",
                &[],
                "feature/profile-page",
                None,
                format!("{bitbucket}?source=feature%2Fprofile-page&t=1"),
            ),
            (
                "git@ssh.dev.azure.com:v3/myorg/myproject/myrepo",
                &[],
                "feature/new",
                None,
                format!("{azure}?sourceRef=feature%2Fnew"),
            ),
            (
                "git@ssh.dev.azure.com:/v3/myorg/myproject/myrepo",
                &[],
                "feature/new",
                None,
                format!("{azure}?sourceRef=feature%2Fnew"),
            ),
            (
                "git@ssh.dev.azure.com:v3/myorg/myproject/myrepo",
                &[],
                "feature/new",
                Some("dev"),
                format!("{azure}?sourceRef=feature%2Fnew&targetRef=dev"),
            ),
            (
                "https://myorg@dev.azure.com/myorg/myproject/_git/myrepo",
                &[],
                "feature/new",
                None,
                format!("{azure}?sourceRef=feature%2Fnew"),
            ),
            (
                "https://myorg@dev.azure.com/myorg/myproject/_git/myrepo",
                &[],
                "feature/new",
                Some("dev"),
                format!("{azure}?sourceRef=feature%2Fnew&targetRef=dev"),
            ),
            (
                "https://mycompany.azuredevops.com/collection/myproject/_git/myrepo",
                azure_server,
                "feature/new",
                None,
                "https://mycompany.azuredevops.com/collection/myproject/_git/myrepo\
                 /pullrequestcreate?sourceRef=feature%2Fnew"
                    .into(),
            ),
            (
                "git@vs-ssh.visualstudio.com:v3/myorg/myproject/myrepo",
                &[("vs-ssh.visualstudio.com", "azuredevops:dev.azure.com")],
                "feature/new",
                None,
                format!("{azure}?sourceRef=feature%2Fnew"),
            ),
            (
                "ssh://git@mycompany.bitbucket.com/myproject/myrepo.git",
                bitbucket_server_service,
                "feature/new",
                None,
                format!("{bitbucket_server}?create&sourceBranch=feature%2Fnew"),
            ),
            (
                "ssh://git@mycompany.bitbucket.com:/myproject/myrepo.git",
                bitbucket_server_service,
                "feature/new",
                None,
                format!("{bitbucket_server}?create&sourceBranch=feature%2Fnew"),
            ),
            (
                "ssh://git@mycompany.bitbucket.com/myproject/myrepo.git",
                bitbucket_server_service,
                "feature/new",
                Some("dev"),
                format!("{bitbucket_server}?create&targetBranch=dev&sourceBranch=feature%2Fnew"),
            ),
            (
                "https://mycompany.bitbucket.com/scm/myproject/myrepo.git",
                bitbucket_server_service,
                "feature/new",
                None,
                format!("{bitbucket_server}?create&sourceBranch=feature%2Fnew"),
            ),
            (
                "ssh://git@mycompany.gitea.io/myproject/myrepo.git",
                gitea_service,
                "feature/new",
                None,
                format!("{gitea}/feature%2Fnew"),
            ),
            (
                "https://mycompany.gitea.io/myproject/myrepo.git",
                gitea_service,
                "feature/new",
                Some("dev"),
                format!("{gitea}/dev...feature%2Fnew"),
            ),
            (
                "git@codeberg.org:johndoe/myrepo.git",
                &[],
                "feature/new",
                None,
                format!("{codeberg}/feature%2Fnew"),
            ),
            (
                "https://codeberg.org/johndoe/myrepo.git",
                &[],
                "feature/new",
                Some("dev"),
                format!("{codeberg}/dev...feature%2Fnew"),
            ),
            (
                "git@bitbucket.org:johndoe/social_network.git",
                &[("bitbucket.org", "bitbucket:bitbucket.org")],
                "feature/profile-page",
                None,
                format!("{bitbucket}?source=feature%2Fprofile-page&t=1"),
            ),
            (
                "git@my.domain.test:johndoe/social_network.git",
                &[("my.domain.test", "gitlab:my.domain.test:1111")],
                "feature/profile-page",
                None,
                "https://my.domain.test:1111/johndoe/social_network/-/merge_requests/new\
                 ?merge_request%5Bsource_branch%5D=feature%2Fprofile-page"
                    .into(),
            ),
            // A malformed service is passed over.
            (
                "git@bitbucket.org:johndoe/social_network.git",
                &[("noservice.work.com", "noservice.work.com")],
                "feature/profile-page",
                None,
                format!("{bitbucket}?source=feature%2Fprofile-page&t=1"),
            ),
            (
                "git@gitlab.com:me/public/repo-with-issues.git",
                &[],
                "feature/someIssue#123",
                Some("master"),
                "https://gitlab.com/me/public/repo-with-issues/-/merge_requests/new\
                 ?merge_request%5Bsource_branch%5D=feature%2FsomeIssue%23123\
                 &merge_request%5Btarget_branch%5D=master"
                    .into(),
            ),
            (
                "git@gitlab.com:me/public/repo-with-issues.git",
                &[],
                "yolo",
                Some("archive/never-ending-feature#666"),
                "https://gitlab.com/me/public/repo-with-issues/-/merge_requests/new\
                 ?merge_request%5Bsource_branch%5D=yolo\
                 &merge_request%5Btarget_branch%5D=archive%2Fnever-ending-feature%23666"
                    .into(),
            ),
        ];
        for (remote_url, services, from, to, expected) in cases {
            assert_eq!(
                &pull_request_url(remote_url, services, from, *to)?,
                expected,
                "{remote_url} {services:?}"
            );
        }
        Ok(())
    }

    /// The path that lazygit's `commitURL` of each service has.
    #[test]
    fn builds_the_urls_of_commits() -> Result<()> {
        let services = BTreeMap::from([(
            "stash.test".to_owned(),
            "bitbucketServer:stash.test".to_owned(),
        )]);
        for (remote_url, expected) in [
            (
                "git@github.com:peter/calculator.git",
                "https://github.com/peter/calculator/commit/abc",
            ),
            (
                "git@bitbucket.org:johndoe/social_network.git",
                "https://bitbucket.org/johndoe/social_network/commits/abc",
            ),
            (
                "git@gitlab.com:me/public/repo-with-issues.git",
                "https://gitlab.com/me/public/repo-with-issues/-/commit/abc",
            ),
            (
                "git@ssh.dev.azure.com:v3/myorg/myproject/myrepo",
                "https://dev.azure.com/myorg/myproject/_git/myrepo/commit/abc",
            ),
            (
                "ssh://git@stash.test/myproject/myrepo.git",
                "https://stash.test/projects/myproject/repos/myrepo/commits/abc",
            ),
            (
                "git@codeberg.org:johndoe/myrepo.git",
                "https://codeberg.org/johndoe/myrepo/commit/abc",
            ),
        ] {
            let repo = HostedRepo::of_remote(remote_url, &services)?;
            assert_eq!(repo.commit_url("abc"), expected);
        }
        Ok(())
    }

    #[test]
    fn says_why_a_remote_has_no_service() {
        let error = |remote_url, services| {
            pull_request_url(remote_url, services, "topic", None).map_err(|error| error.to_string())
        };
        assert_eq!(
            error("git@something.com:peter/calculator.git", &[]),
            Err("Unsupported git service".into())
        );
        assert_eq!(
            error(
                "git@my.domain.test:johndoe/social_network.git",
                &[("my.domain.test", "gitlab:my.domain.test:1111:2222")]
            ),
            Err(
                "Unsupported git service\nUnexpected format for git service: \
                 'gitlab:my.domain.test:1111:2222'. Expected something like \
                 'github.com:github.com'"
                    .into()
            )
        );
        assert_eq!(
            error(
                "git@invalid.work.com:johndoe/social_network.git",
                &[("invalid.work.com", "noservice:invalid.work.com")]
            ),
            Err(
                "Unsupported git service\nUnknown git service type: 'noservice'. Expected one \
                 of github, bitbucket, gitlab, azuredevops, bitbucketServer, gitea, codeberg"
                    .into()
            )
        );
    }

    #[test]
    fn escapes_as_go_does() {
        assert_eq!(query_escape("a b/c~d*e"), "a+b%2Fc~d%2Ae");
    }

    #[test]
    fn matches_only_the_remotes_host() {
        for remote in [
            "https://evil.com/github.com/owner/repo.git",
            "https://evil-github.com/owner/repo.git",
            "git@evil.com:github.com/owner/repo.git",
            "https://github.com.evil.com/owner/repo.git",
            "https://github.com-work/owner/repo.git",
            "git@github.com-work.evil.com:owner/repo.git",
            "git@evil-github.com:owner/repo.git",
        ] {
            assert!(
                HostedRepo::of_remote(remote, &BTreeMap::new()).is_err(),
                "{remote} must not match github.com"
            );
        }
        assert!(
            HostedRepo::of_remote("https://github.com:443/owner/repo.git", &BTreeMap::new())
                .is_ok()
        );
    }

    #[test]
    fn matches_ssh_aliases_of_a_domain() -> Result<()> {
        for remote in [
            "git@github.com-work:owner/repo.git",
            "github.com-work:owner/repo.git",
            "ssh://git@github.com-work/owner/repo.git",
        ] {
            let repo = HostedRepo::of_remote(remote, &BTreeMap::new())
                .with_context(|| remote.to_owned())?;
            assert_eq!(repo.url, "https://github.com/owner/repo", "{remote}");
        }
        let services = BTreeMap::from([(
            "github.com-work".to_owned(),
            "github:github.example.com".to_owned(),
        )]);
        assert_eq!(
            HostedRepo::of_remote("git@github.com-work:owner/repo.git", &services)?.web_domain,
            "github.example.com"
        );
        Ok(())
    }
}

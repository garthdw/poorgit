//! The pull requests of a repository on GitHub that are open to review.

use anyhow::Result;
use serde::Deserialize;

use crate::HostedRepo;
use crate::github::{self, Gh, Login, NODE_FIELDS, PullRequest};

/// An open pull request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reviewable {
    pub repo: HostedRepo,
    /// GitHub's node ID.
    pub id: String,
    pub pull_request: PullRequest,
    /// Empty once the account is deleted.
    pub author: String,
    /// The tip of the branch it goes into.
    pub base: String,
    pub head: String,
}

#[derive(Deserialize)]
struct Found {
    repository: Repository,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Repository {
    pull_requests: Nodes<Node>,
}

#[derive(Deserialize)]
struct Nodes<T> {
    nodes: Vec<T>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Node {
    #[serde(flatten)]
    pull_request: github::Node,
    id: String,
    base_ref_oid: String,
    head_ref_oid: String,
    author: Option<Login>,
}

impl Gh {
    /// The open pull requests into `repo`, the last updated first, as many as 50.
    pub fn reviewable(&self, repo: &HostedRepo) -> Result<Vec<Reviewable>> {
        let found: Found = self.graphql(
            &repo.web_domain,
            &format!(
                "query($owner: String!, $repo: String!) {{
  repository(owner: $owner, name: $repo) {{
    pullRequests(first: 50, states: OPEN, orderBy: {{field: UPDATED_AT, direction: DESC}}) {{
      nodes {{ {NODE_FIELDS} id baseRefOid headRefOid author {{ login }} }}
    }}
  }}
}}"
            ),
            &[("owner", &repo.owner), ("repo", &repo.name)],
        )?;
        let nodes = found.repository.pull_requests.nodes.into_iter();
        Ok(nodes
            .map(|node| Reviewable {
                repo: repo.clone(),
                id: node.id,
                pull_request: node.pull_request.into(),
                author: node.author.map_or_else(String::new, |author| author.login),
                base: node.base_ref_oid,
                head: node.head_ref_oid,
            })
            .collect())
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::collections::BTreeMap;

    use pretty_assertions::assert_eq;

    use super::*;
    use crate::github::{Checks, State, fake_gh};

    #[test]
    fn lists_the_open_pull_requests() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let gh = fake_gh(
            dir.path(),
            r#"cat <<'JSON'
{"data": {"repository": {"pullRequests": {"nodes": [
  {"id": "PR_2", "number": 2, "title": "Add feature", "headRefName": "feature",
   "state": "OPEN", "isDraft": false, "url": "https://github.com/me/repo/pull/2",
   "headRef": {"target": {"statusCheckRollup": {"state": "SUCCESS"}}},
   "headRepositoryOwner": {"login": "contributor"},
   "baseRefOid": "base", "headRefOid": "head", "author": {"login": "contributor"}},
  {"id": "PR_1", "number": 1, "title": "Draft", "headRefName": "draft",
   "state": "OPEN", "isDraft": true, "url": "https://github.com/me/repo/pull/1",
   "headRef": null, "headRepositoryOwner": null,
   "baseRefOid": "base", "headRefOid": "other", "author": null}
]}}}}
JSON"#,
        )?;
        let repo = HostedRepo::of_remote("git@github.com:me/repo.git", &BTreeMap::new())?;
        let add_feature = Reviewable {
            repo: repo.clone(),
            id: "PR_2".into(),
            pull_request: PullRequest {
                head_ref_name: "feature".into(),
                head_owner: "contributor".into(),
                number: 2,
                title: "Add feature".into(),
                state: State::Open,
                checks: Some(Checks::Success),
                url: "https://github.com/me/repo/pull/2".into(),
            },
            author: "contributor".into(),
            base: "base".into(),
            head: "head".into(),
        };
        let draft = Reviewable {
            id: "PR_1".into(),
            pull_request: PullRequest {
                head_ref_name: "draft".into(),
                head_owner: String::new(),
                number: 1,
                title: "Draft".into(),
                state: State::Draft,
                checks: None,
                url: "https://github.com/me/repo/pull/1".into(),
            },
            author: String::new(),
            head: "other".into(),
            ..add_feature.clone()
        };
        assert_eq!(gh.reviewable(&repo)?, [add_feature, draft]);
        Ok(())
    }
}

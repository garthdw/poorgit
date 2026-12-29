use std::collections::{BTreeMap, BTreeSet};
use std::process::Command;

use anyhow::{Result, ensure};
use pretty_assertions::assert_eq;
use serde::Deserialize;

#[derive(Deserialize)]
struct Metadata {
    packages: Vec<Package>,
    workspace_members: Vec<String>,
    resolve: Resolve,
}

#[derive(Deserialize)]
struct Package {
    id: String,
    name: String,
}

#[derive(Deserialize)]
struct Resolve {
    nodes: Vec<Node>,
}

#[derive(Deserialize)]
struct Node {
    id: String,
    deps: Vec<Dependency>,
}

#[derive(Deserialize)]
struct Dependency {
    #[serde(rename = "pkg")]
    id: String,
    dep_kinds: Vec<DependencyKind>,
}

#[derive(Deserialize)]
struct DependencyKind {
    kind: Option<String>,
}

/// Every package that `member` is built from, itself included. Its tests may use others.
fn built_from<'a>(member: &'a str, nodes: &BTreeMap<&str, &'a Node>) -> BTreeSet<&'a str> {
    let mut found = BTreeSet::new();
    let mut remaining = vec![member];
    while let Some(id) = remaining.pop() {
        if !found.insert(id) {
            continue;
        }
        remaining.extend(
            nodes
                .get(id)
                .into_iter()
                .flat_map(|node| &node.deps)
                .filter(|dependency| {
                    dependency
                        .dep_kinds
                        .iter()
                        .any(|kind| kind.kind.as_deref() != Some("dev"))
                })
                .map(|dependency| dependency.id.as_str()),
        );
    }
    found
}

fn read_metadata() -> Result<Metadata> {
    let output = Command::new(env!("CARGO"))
        .args([
            "metadata",
            "--format-version=1",
            "--all-features",
            "--locked",
        ])
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .output()?;
    ensure!(
        output.status.success(),
        "cargo metadata failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(serde_json::from_slice(&output.stdout)?)
}

impl Metadata {
    fn names(&self) -> BTreeMap<&str, &str> {
        self.packages
            .iter()
            .map(|package| (package.id.as_str(), package.name.as_str()))
            .collect()
    }
}

#[test]
fn only_the_tui_is_built_from_ratatui_or_crossterm() -> Result<()> {
    let metadata = read_metadata()?;
    let names = metadata.names();
    let nodes: BTreeMap<_, _> = metadata
        .resolve
        .nodes
        .iter()
        .map(|node| (node.id.as_str(), node))
        .collect();

    let terminal_crates: BTreeSet<_> = metadata
        .workspace_members
        .iter()
        .filter(|member| {
            built_from(member, &nodes)
                .iter()
                .filter_map(|id| names.get(id))
                .any(|name| name.starts_with("ratatui") || name.starts_with("crossterm"))
        })
        .filter_map(|member| names.get(member.as_str()).copied())
        .collect();
    assert_eq!(terminal_crates, BTreeSet::from(["poorgit", "poorgit-ui"]));
    Ok(())
}

#[test]
fn only_the_crates_that_own_a_library_depend_on_it() -> Result<()> {
    let metadata = read_metadata()?;
    let names = metadata.names();
    let dependents = |library: &str| -> BTreeSet<&str> {
        metadata
            .resolve
            .nodes
            .iter()
            .filter(|node| metadata.workspace_members.contains(&node.id))
            .filter(|node| {
                node.deps
                    .iter()
                    .any(|dependency| names.get(dependency.id.as_str()) == Some(&library))
            })
            .filter_map(|node| names.get(node.id.as_str()).copied())
            .collect()
    };
    assert_eq!(
        dependents("libghostty-vt"),
        BTreeSet::from(["poorgit-term"])
    );
    assert_eq!(dependents("gix"), BTreeSet::from(["poorgit-git"]));
    assert_eq!(
        dependents("osc1717e"),
        BTreeSet::from([
            "poorgit-diff",
            "poorgit-renderer",
            "poorgit-term",
            "poorgit-ui",
        ])
    );
    Ok(())
}

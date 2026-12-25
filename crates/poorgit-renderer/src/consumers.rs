//! What depends on an entity, as a renderer's `consumersCommand` reports it.

use std::path::Path;

use anyhow::{Context as _, Result};
use poorgit_config::{DiffRenderer, Git};
use poorgit_platform::shell::quote;
use serde::Deserialize;

use crate::{resolve_setting, run_json_command};

/// What the consumers were asked of.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConsumersRequest {
    /// The renderer in `git.diffRenderers` whose `consumersCommand` is asked.
    pub renderer: usize,
    pub entity: String,
    /// Relative to the repo root.
    pub path: String,
    /// How many steps of dependents; 0 for all of them.
    pub depth: u32,
}

impl ConsumersRequest {
    /// The same, at the next depth.
    pub fn deeper(&self) -> Self {
        Self {
            depth: next_depth(self.depth),
            ..self.clone()
        }
    }
}

/// What depends on the entity `request` names, as its renderer's `consumersCommand` reports.
pub fn find_consumers(git: &Git, workdir: &Path, request: &ConsumersRequest) -> Result<Consumers> {
    let renderer = git
        .diff_renderers
        .get(request.renderer)
        .context("The diff renderer has no consumersCommand")?;
    let command = consumers_command(
        renderer,
        &ConsumersValues {
            entity: &request.entity,
            path: &request.path,
            depth: request.depth,
        },
    )?;
    run_consumers_command(&command, workdir)
}

/// What a renderer's `consumersCommand` is asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConsumersValues<'a> {
    pub entity: &'a str,
    /// Relative to the repo root.
    pub path: &'a str,
    /// How many steps of dependents to list; 0 for all of them.
    pub depth: u32,
}

/// `renderer`'s `consumersCommand` with `values` filled in, the text ones quoted.
pub fn consumers_command(renderer: &DiffRenderer, values: &ConsumersValues) -> Result<String> {
    resolve_setting(
        "consumersCommand",
        &renderer.consumers_command,
        minijinja::context! {
            entity => quote(values.entity),
            path => quote(values.path),
            depth => values.depth,
        },
    )
}

/// Runs `command`, a `consumersCommand` resolved, in `workdir`, the repo's root, and reads what it
/// prints. A command that fails is reported with the first line of its stderr.
pub fn run_consumers_command(command: &str, workdir: &Path) -> Result<Consumers> {
    run_json_command("consumersCommand", "consumers", command, workdir)
}

/// The depth after `depth` as it is cycled: 1, 2, all (0), and 1 again.
pub fn next_depth(depth: u32) -> u32 {
    match depth {
        1 => 2,
        2 => 0,
        _ => 1,
    }
}

/// The report a `consumersCommand` prints, `schemaVersion` 1. Only what is shown is read, so a
/// renderer may add more.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Consumers {
    entity: Named,
    basis: String,
    pub complete: bool,
    incomplete_reasons: Vec<Reason>,
    dependents: Vec<Location>,
    tests: Vec<Location>,
    possible_callers: Vec<PossibleCaller>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
struct Named {
    name: String,
    breadcrumb: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
struct Reason {
    detail: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
struct Location {
    name: String,
    breadcrumb: Vec<String>,
    file: String,
    line: u32,
    depth: u32,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
struct PossibleCaller {
    name: String,
    file: String,
    line: u32,
    sites: Vec<Site>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
struct Site {
    kind: String,
    line: u32,
}

/// A consumer as it is listed: what kind it is (`d1`, `test` or `?`), what it is called, and
/// where to go to see it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Consumer {
    pub kind: String,
    pub name: String,
    /// Relative to the repo root.
    pub file: String,
    pub line: u32,
    /// For a possible caller, the places it refers to the entity.
    pub detail: String,
}

impl Consumer {
    pub fn location(&self) -> String {
        format!("{}:{}", self.file, self.line)
    }
}

impl Consumers {
    /// The entity's name, by what contains it.
    pub fn entity_name(&self) -> String {
        name_without_file(&self.entity.breadcrumb, &self.entity.name)
    }

    /// The entity's own name, which a report found by name still refers to it by.
    pub fn entity_short_name(&self) -> &str {
        &self.entity.name
    }

    /// Whether the consumers were found by name rather than from a graph of the code.
    pub fn is_approximate(&self) -> bool {
        self.basis == "textual"
    }

    /// The dependents, nearest first, then the tests.
    pub fn confirmed(&self) -> Vec<Consumer> {
        let mut dependents: Vec<&Location> = self.dependents.iter().collect();
        dependents.sort_by_key(|dependent| dependent.depth);
        let consumer = |kind: String, location: &Location| Consumer {
            kind,
            name: name_without_file(&location.breadcrumb, &location.name),
            file: location.file.clone(),
            line: location.line,
            detail: String::new(),
        };
        let dependents = dependents
            .into_iter()
            .map(|dependent| consumer(format!("d{}", dependent.depth), dependent));
        let tests = self.tests.iter().map(|test| consumer("test".into(), test));
        dependents.chain(tests).collect()
    }

    /// What may call the entity without the graph showing it. A caller with one place that
    /// refers to the entity is opened there rather than at its own start.
    pub fn possible(&self) -> Vec<Consumer> {
        self.possible_callers
            .iter()
            .map(|caller| Consumer {
                kind: "?".into(),
                name: caller.name.clone(),
                file: caller.file.clone(),
                line: match &caller.sites[..] {
                    [site] => site.line,
                    _ => caller.line,
                },
                detail: caller
                    .sites
                    .iter()
                    .map(|site| format!("{} at line {}", site.kind, site.line))
                    .collect::<Vec<_>>()
                    .join("\n"),
            })
            .collect()
    }

    /// Why the report is incomplete.
    pub fn incomplete_reasons(&self) -> String {
        self.incomplete_reasons
            .iter()
            .map(|reason| reason.detail.as_str())
            .collect::<Vec<_>>()
            .join("; ")
    }
}

/// A breadcrumb starts with the file, which a consumer gives on its own.
fn name_without_file(breadcrumb: &[String], fallback: &str) -> String {
    match breadcrumb {
        [] => fallback.to_owned(),
        [only] => only.clone(),
        [_, rest @ ..] => rest.join(" › "),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    const REPORT: &str = r#"{
      "schemaVersion": 1,
      "somethingNew": {"ignored": true},
      "entity": {"id": "src/cart.ts::function::formatPrice", "name": "formatPrice", "kind": "function",
                 "breadcrumb": ["src/cart.ts", "formatPrice"], "file": "src/cart.ts"},
      "basis": "graph", "depth": 2, "complete": false,
      "incompleteReasons": [{"code": "value_refs", "detail": "1 name used as a value"}, {"code": "x", "detail": "another"}],
      "dependents": [
        {"name": "render", "breadcrumb": ["src/checkout.ts", "Page", "render"], "file": "src/checkout.ts", "line": 12, "depth": 2},
        {"name": "onAdd", "breadcrumb": ["src/checkout.ts", "onAdd"], "file": "src/checkout.ts", "line": 3, "depth": 1}
      ],
      "tests": [{"name": "formats", "breadcrumb": ["src/cart.spec.ts", "cart", "formats"], "file": "src/cart.spec.ts", "line": 5}],
      "possibleCallers": [
        {"name": "register", "kind": "function", "file": "src/events.ts", "line": 8, "sites": [{"kind": "value_ref", "line": 9}]},
        {"name": "wire", "kind": "function", "file": "src/events.ts", "line": 20, "sites": [{"kind": "value_ref", "line": 21}, {"kind": "value_ref", "line": 25}]}
      ]
    }"#;

    fn consumer(kind: &str, name: &str, file: &str, line: u32, detail: &str) -> Consumer {
        Consumer {
            kind: kind.into(),
            name: name.into(),
            file: file.into(),
            line,
            detail: detail.into(),
        }
    }

    #[test]
    fn reads_a_report() -> Result<()> {
        let report: Consumers = serde_json::from_str(REPORT)?;
        assert_eq!(report.entity_name(), "formatPrice");
        assert!(!report.complete);
        assert!(!report.is_approximate());
        assert_eq!(
            report.incomplete_reasons(),
            "1 name used as a value; another"
        );
        assert_eq!(
            report.confirmed(),
            [
                consumer("d1", "onAdd", "src/checkout.ts", 3, ""),
                consumer("d2", "Page › render", "src/checkout.ts", 12, ""),
                consumer("test", "cart › formats", "src/cart.spec.ts", 5, ""),
            ],
            "nearest dependents first, then the tests, without the file in the name"
        );
        assert_eq!(
            report.possible(),
            [
                consumer("?", "register", "src/events.ts", 9, "value_ref at line 9"),
                consumer(
                    "?",
                    "wire",
                    "src/events.ts",
                    20,
                    "value_ref at line 21\nvalue_ref at line 25"
                ),
            ],
            "a single site is where the caller is opened"
        );
        assert_eq!(report.confirmed()[0].location(), "src/checkout.ts:3");
        Ok(())
    }

    #[test]
    fn names_without_the_file() {
        let names = |names: &[&str]| {
            names
                .iter()
                .map(|&name| name.to_owned())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            name_without_file(&names(&["src/cart.ts", "Cart", "addItem"]), "addItem"),
            "Cart › addItem"
        );
        assert_eq!(
            name_without_file(&names(&["imports"]), "x"),
            "imports",
            "a lone element is not a file"
        );
        assert_eq!(name_without_file(&[], "fallback"), "fallback");
    }

    #[test]
    fn cycles_the_depth() {
        assert_eq!(next_depth(1), 2);
        assert_eq!(next_depth(2), 0);
        assert_eq!(next_depth(0), 1);
    }

    #[test]
    fn fills_in_and_runs_the_command() -> Result<()> {
        let renderer = DiffRenderer {
            consumers_command: "printf '%s' {{ entity }} {{ depth }} {{ path }}".into(),
            ..DiffRenderer::default()
        };
        let values = ConsumersValues {
            entity: "a b",
            path: "src/a.ts",
            depth: 0,
        };
        assert_eq!(
            consumers_command(&renderer, &values)?,
            "printf '%s' \"a b\" 0 \"src/a.ts\""
        );
        let dir = tempfile::tempdir()?;
        std::fs::write(dir.path().join("report.json"), REPORT)?;
        let report = run_consumers_command("cat report.json", dir.path())?;
        assert_eq!(report.entity_name(), "formatPrice");
        Ok(())
    }

    #[test]
    fn reports_a_failing_command_or_other_output() {
        let error = |command| {
            run_consumers_command(command, Path::new("."))
                .map_or_else(|error| format!("{error:#}"), |_| "no error".into())
        };
        assert_eq!(
            error("printf 'no report for depth 3\\nsecond line' >&2; exit 1"),
            "The consumersCommand failed: no report for depth 3"
        );
        assert!(
            error("echo not json").starts_with(
                "The consumersCommand didn't print the consumers as JSON: expected ident"
            ),
            "{}",
            error("echo not json")
        );
        assert!(
            consumers_command(
                &DiffRenderer::default(),
                &ConsumersValues {
                    entity: "e",
                    path: "p",
                    depth: 1
                }
            )
            .is_err(),
            "without a command"
        );
    }
}

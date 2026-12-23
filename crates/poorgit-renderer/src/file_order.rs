//! The order to read the files of a diff in, as a renderer's `fileOrderCommand` reports it.

use std::path::Path;

use anyhow::Result;
use poorgit_config::DiffRenderer;
use poorgit_platform::shell::quote;
use serde::Deserialize;

use crate::{resolve_setting, run_json_command};

/// The files that change from commit `from` to `to`, or to the working tree if it is `None`, in the
/// order that `renderer`'s `fileOrderCommand` gives. It runs in `workdir`, the repo's root.
pub fn file_order(
    renderer: &DiffRenderer,
    workdir: &Path,
    from: &str,
    to: Option<&str>,
) -> Result<Vec<String>> {
    /// Only the paths are read, so the command may print a whole report of the diff.
    #[derive(Deserialize)]
    struct Report {
        files: Vec<Changed>,
    }
    #[derive(Deserialize)]
    struct Changed {
        path: String,
    }
    const NAME: &str = "fileOrderCommand";
    let values = minijinja::context! { from => quote(from), to => to.map(quote) };
    let command = resolve_setting(NAME, &renderer.file_order_command, values)?;
    let report: Report = run_json_command(NAME, "files", &command, workdir)?;
    Ok(report.files.into_iter().map(|file| file.path).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    #[test]
    fn reads_the_order_or_says_why_there_is_none() {
        let order = |command: &str| {
            let renderer = DiffRenderer {
                file_order_command: command.into(),
                ..DiffRenderer::default()
            };
            file_order(&renderer, Path::new("."), "base", Some("head"))
                .map_err(|error| format!("{error:#}"))
        };
        assert_eq!(
            order(
                r#"echo '{"schemaVersion": 1, "files": [{"path": "'{{ from }}..{{ to }}'", "entities": []}, {"path": "a"}]}'"#
            ),
            Ok(vec!["base..head".into(), "a".into()])
        );
        assert_eq!(
            order("printf 'unknown order\nusage' >&2; exit 2"),
            Err("The fileOrderCommand failed: unknown order".into())
        );
        let refused = order("echo a").err().unwrap_or_default();
        assert!(
            refused.starts_with("The fileOrderCommand didn't print the files as JSON"),
            "{refused}"
        );
    }

    #[test]
    fn leaves_out_the_end_for_the_working_tree() -> Result<()> {
        let renderer = DiffRenderer {
            file_order_command:
                r#"echo '{"files": [{"path": "'{{ from }}{% if to %}..{{ to }}{% endif %}'"}]}'"#
                    .into(),
            ..DiffRenderer::default()
        };
        let order = |to| file_order(&renderer, Path::new("."), "base", to);
        assert_eq!(order(None)?, ["base"]);
        assert_eq!(order(Some("head"))?, ["base..head"]);
        Ok(())
    }
}
